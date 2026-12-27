//! Addresses of proxies, SSH servers, Ligolo-ng servers and Tailscale networks.

use super::error::{refused, Result};
use super::json::{map, Map};
use super::net::{is_address, Net};
use super::text::{is_digits, is_host_name, is_name, is_space, lines, number, quoted, strip};
use super::uri::{bracketed, host_port, quote, redact, split, unquote, NotAPort, Query, Uri};

pub const PROXY_SCHEMES: [&str; 6] = ["http", "https", "socks5", "socks5h", "socks4", "socks4a"];

/// A host name or an IP address that is safe in a config file and on a command line.
pub fn host_token(host: &str, label: &str) -> Result<String> {
    let token = strip(host);
    let token = token
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .unwrap_or(token);
    let printable = token.chars().all(|c| c.is_ascii_graphic());
    if token.is_empty() || token.len() > 253 || token.starts_with('-') || !printable {
        return refused(format!("Invalid {label}: {}", quoted(host)));
    }
    if !is_address(token) && !is_host_name(token) {
        return refused(format!("Invalid {label} hostname: {}", quoted(host)));
    }
    Ok(token.to_string())
}

fn port_or(uri: &Uri, default: u16, what: &str, shown: &str) -> Result<u16> {
    match uri.port() {
        Ok(port) => Ok(port.filter(|p| *p != 0).unwrap_or(default)),
        Err(NotAPort) => refused(format!("Invalid {what} port in {}", quoted(shown))),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proxy {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub uri: String,
}

impl Proxy {
    /// `scheme://[user:password@]host:port`, or `host:port` for SOCKS5.
    pub fn parse(text: &str) -> Result<Proxy> {
        let mut text = strip(text).to_string();
        let bare = |text: &str| {
            let Some((host, port)) = text.split_once(':') else {
                return false;
            };
            let name = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c);
            !host.is_empty() && host.chars().all(name) && port.len() <= 5 && is_digits(port)
        };
        if bare(&text) {
            text.insert_str(0, "socks5h://");
        }
        let shown = quoted(&redact(&text));
        if !is_plain_uri(&text) {
            return refused(format!("Invalid or unsafe proxy URI: {shown}"));
        }
        let uri = split(&text, "proxy URI")?;
        if !PROXY_SCHEMES.contains(&uri.scheme.as_str()) {
            return refused(format!(
                "Unsupported proxy scheme {} in {shown} (expected {})",
                quoted(&uri.scheme),
                PROXY_SCHEMES.join(", ")
            ));
        }
        let host = uri.host();
        if host.is_empty() {
            return refused(format!("Missing proxy host in {shown}"));
        }
        let port = match uri.port() {
            Err(NotAPort) => return refused(format!("Invalid proxy port in {shown}")),
            Ok(None | Some(0)) => {
                return refused(format!(
                    "Proxy URI must include a valid port (1..65535): {shown}"
                ));
            }
            Ok(Some(port)) => port,
        };
        // The proxy resolves names, so that no DNS question leaves this device.
        let scheme = match uri.scheme.as_str() {
            "socks5" => "socks5h",
            "socks4" => "socks4a",
            other => other,
        };
        let user = unquote(uri.user());
        let password = unquote(uri.password().unwrap_or_default());
        let mut login = String::new();
        if !user.is_empty() {
            login = quote(&user, "");
            if uri.password().is_some() {
                login += &format!(":{}", quote(&password, ""));
            }
            login.push('@');
        }
        Ok(Proxy {
            scheme: scheme.into(),
            uri: format!("{scheme}://{login}{}", host_port(&host, port)),
            host,
            port,
            user,
            password,
        })
    }

    pub fn is_socks5(&self) -> bool {
        self.scheme.starts_with("socks5")
    }

    pub fn has_login(&self) -> bool {
        !self.user.is_empty() || !self.password.is_empty()
    }

    pub fn is_usb_host(&self) -> bool {
        self.host.starts_with("10.55.0.")
    }
}

/// No character that could end a quoted word in `proxy.env` or in an APT config.
fn is_plain_uri(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        && !rest.is_empty()
        && !rest.contains(|c: char| is_space(c) || "'\"`\\;$|&<>()".contains(c))
}

/// The server in a `hev-socks5-tunnel` config.
pub fn upstream_of_yaml(yaml: &str) -> Option<String> {
    let mut section = String::new();
    let [mut address, mut port, mut user, mut password] = [const { String::new() }; 4];
    for line in lines(yaml) {
        let line = line
            .split('#')
            .next()
            .unwrap_or_default()
            .trim_end_matches(is_space);
        let words = strip(line);
        if words.is_empty() {
            continue;
        }
        if !line.starts_with(' ') && words.ends_with(':') {
            section = words[..words.len() - 1].to_lowercase();
            continue;
        }
        let Some((name, value)) = line.split_once(':').filter(|_| section == "socks5") else {
            continue;
        };
        let value = strip(value);
        let inner = |quote: char| value.strip_prefix(quote)?.strip_suffix(quote);
        let value = match (inner('\''), inner('"')) {
            (Some(inner), _) => inner.replace("''", "'"),
            (_, Some(inner)) => inner.to_string(),
            _ => value.to_string(),
        };
        match strip(name).to_lowercase().as_str() {
            "address" => address = value,
            "port" => port = value,
            "username" => user = value,
            "password" => password = value,
            _ => {}
        }
    }
    if address.is_empty() || !is_digits(&port) {
        return None;
    }
    let mut login = quote(&user, "");
    if !user.is_empty() {
        if !password.is_empty() {
            login += &format!(":{}", quote(&password, ""));
        }
        login.push('@');
    }
    let host = if address.starts_with('[') {
        address
    } else {
        bracketed(&address)
    };
    Some(format!("socks5h://{login}{host}:{port}"))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ssh {
    pub user: String,
    pub host: String,
    pub port: u16,
    pub remote_forwards: Vec<String>,
}

/// `PORT`, or `PORT:127.0.0.1:PORT`. Only this device can be the target.
pub fn remote_forward(text: &str) -> Result<String> {
    let parts = || {
        let text = strip(text);
        let text = text.strip_prefix("127.0.0.1:").unwrap_or(text);
        let digits = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        let (port, rest) = text.split_at(digits);
        if port.starts_with('0') || port.is_empty() || port.len() > 5 {
            return None;
        }
        if rest.is_empty() {
            return Some((port, None));
        }
        let target = match rest.strip_prefix(':') {
            Some(target) => target,
            None => rest.strip_prefix(is_space)?.trim_start_matches(is_space),
        };
        let target = target.strip_prefix("127.0.0.1:")?;
        (is_digits(target) && !target.starts_with('0') && target.len() <= 5)
            .then_some((port, Some(target)))
    };
    let Some((port, target)) = parts() else {
        return refused(format!(
            "Invalid or unsafe SSH RemoteForward {} (expected '<port>' or '<port>:127.0.0.1:<port>')",
            quoted(text)
        ));
    };
    if number(port, 1..=65535).is_none() {
        return refused(format!("Invalid SSH RemoteForward port {port}"));
    }
    match target {
        None => Ok(port.to_string()),
        Some(target) if number(target, 1..=65535).is_none() => {
            refused(format!("Invalid SSH RemoteForward target port {target}"))
        }
        Some(target) => Ok(format!("{port} 127.0.0.1:{target}")),
    }
}

pub fn remote_forwards<'a>(items: impl Iterator<Item = &'a str>) -> Result<Vec<String>> {
    items
        .filter(|item| !strip(item).is_empty())
        .map(remote_forward)
        .collect()
}

impl Ssh {
    /// `[ssh://][user@]host[:port][?rfwd=...]`
    pub fn parse(text: &str) -> Result<Ssh> {
        let text = strip(text);
        let shown = quoted(&redact(text));
        if text.is_empty() || !text.chars().all(|c| c.is_ascii_graphic()) {
            return refused(format!("Invalid SSH endpoint: {shown}"));
        }
        let text = if text.contains("://") {
            text.to_string()
        } else {
            format!("ssh://{text}")
        };
        let shown = redact(&text);
        let uri = split(&text, "SSH endpoint")?;
        if uri.scheme != "ssh" {
            return refused(format!("Expected ssh:// endpoint, got {}", quoted(&shown)));
        }
        if uri.host().is_empty() {
            return refused(format!("Missing SSH host in {}", quoted(&shown)));
        }
        let host = host_token(&uri.host(), "SSH host")?;
        let port = port_or(&uri, 22, "SSH", &shown)?;
        let user = strip(&unquote(uri.user())).to_string();
        if !user.is_empty() && !is_name(&user) {
            return refused("Invalid SSH username (use letters, digits, '_', '.', '-')");
        }
        let query = Query::parse(&uri.query);
        if ["key", "identity", "identity_file"]
            .iter()
            .any(|name| query.has(name))
        {
            return refused(
                "External SSH identity_file paths are not permitted in URIs or profiles",
            );
        }
        Ok(Ssh {
            user,
            host,
            port,
            remote_forwards: remote_forwards(query.all("rfwd"))?,
        })
    }

    pub fn uri(&self) -> String {
        let at = if self.user.is_empty() { "" } else { "@" };
        format!(
            "ssh://{}{at}{}",
            self.user,
            host_port(&self.host, self.port)
        )
    }

    pub fn to_json(&self) -> Map {
        map! {
            "user" => self.user.as_str(),
            "host" => self.host.as_str(),
            "port" => self.port,
            "remote_forwards" => self.remote_forwards.clone(),
            "uri" => self.uri(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ligolo {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub insecure: bool,
}

pub fn is_fingerprint(text: &str) -> bool {
    (16..=192).contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
}

impl Ligolo {
    /// `[ligolo://]host[:port][?fp=SHA256&insecure=1]`
    pub fn parse(text: &str) -> Result<Ligolo> {
        let text = strip(text);
        let text = if text.contains("://") {
            text.to_string()
        } else {
            format!("ligolo://{text}")
        };
        let shown = redact(&text);
        let uri = split(&text, "Ligolo-ng endpoint")?;
        if uri.scheme != "ligolo" {
            return refused(format!(
                "Expected ligolo:// endpoint, got {}",
                quoted(&shown)
            ));
        }
        let host = uri.host();
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
        {
            return refused(format!("Invalid Ligolo-ng host in {}", quoted(&shown)));
        }
        let port = port_or(&uri, 443, "Ligolo-ng", &shown)?;
        let query = Query::parse(&uri.query);
        let fingerprint = query
            .first("fp")
            .or_else(|| query.first("fingerprint"))
            .unwrap_or_default();
        if !fingerprint.is_empty() && !is_fingerprint(fingerprint) {
            return refused("Invalid Ligolo-ng TLS fingerprint (expected hex SHA256)");
        }
        Ok(Ligolo {
            host,
            port,
            fingerprint: fingerprint.into(),
            insecure: query.is_on(["insecure", "ignore-cert"]),
        })
    }

    pub fn connect(&self) -> String {
        host_port(&self.host, self.port)
    }

    pub fn uri(&self) -> String {
        format!("ligolo://{}", self.connect())
    }

    pub fn to_json(&self) -> Map {
        map! {
            "host" => self.host.as_str(),
            "port" => self.port,
            "connect" => self.connect(),
            "fingerprint" => self.fingerprint.as_str(),
            "insecure" => self.insecure,
            "uri" => self.uri(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tailscale {
    pub authkey: String,
    /// `auto`, `none`, or networks with commas between them.
    pub routes: String,
    pub login_server: String,
    pub hostname: String,
}

pub const TAILSCALE_SHOWN: &str = "tailscale://***";

impl Tailscale {
    /// `tailscale://KEY[?routes=...&login_server=...&hostname=...]`, or only the key.
    pub fn parse(text: &str) -> Result<Tailscale> {
        let mut text = strip(text).to_string();
        if text.starts_with("tskey-") {
            text.insert_str(0, "tailscale://");
        }
        let Some((_, after)) = text.split_once("://") else {
            return refused("Tailscale dropbox requires tailscale://<authkey> or tskey-auth-...");
        };
        let uri = split(&text, "Tailscale endpoint")?;
        if uri.scheme != "tailscale" {
            let shown = quoted(&redact(&text));
            return refused(format!("Expected tailscale:// endpoint, got {shown}"));
        }
        // Not `uri.host()`: that is in lower case, and a key is not.
        let key = after
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_matches('/');
        let key = unquote(key.split('@').next().unwrap_or_default());
        let key = strip(&key);
        if key.is_empty() || key.contains(is_space) {
            return refused("Missing or invalid Tailscale authkey");
        }
        let query = Query::parse(&uri.query);
        let first = |name| strip(query.first(name).unwrap_or_default()).to_string();
        let mut routes = first("routes");
        if routes.is_empty() {
            routes = "auto".into();
        }
        if routes != "auto" && routes != "none" {
            let mut nets = Vec::new();
            for item in routes.split(',').map(strip) {
                match Net::parse(item) {
                    Some(net) => nets.push(net.network().to_string()),
                    None => return refused(format!("Invalid Tailscale route {}", quoted(item))),
                }
            }
            routes = nets.join(",");
        }
        let mut login_server = first("login_server");
        if login_server.is_empty() {
            login_server = first("login-server");
        }
        if !login_server.is_empty() && !is_web_address(&login_server) {
            let shown = quoted(&redact(&login_server));
            return refused(format!("Invalid Tailscale login_server URL: {shown}"));
        }
        let hostname = first("hostname");
        let name = |c: char| c.is_ascii_alphanumeric();
        if !hostname.is_empty()
            && (hostname.len() > 63
                || !hostname.starts_with(name)
                || !hostname.chars().all(|c| name(c) || c == '-'))
        {
            return refused(format!("Invalid Tailscale hostname: {}", quoted(&hostname)));
        }
        Ok(Tailscale {
            authkey: key.into(),
            routes,
            login_server,
            hostname,
        })
    }

    pub fn to_json(&self) -> Map {
        map! {
            "authkey" => self.authkey.as_str(),
            "routes" => self.routes.as_str(),
            "login_server" => self.login_server.as_str(),
            "hostname" => self.hostname.as_str(),
            "uri" => TAILSCALE_SHOWN,
        }
    }
}

fn is_web_address(text: &str) -> bool {
    let rest = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.:/-".contains(c))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why<T: std::fmt::Debug>(got: Result<T>) -> String {
        got.unwrap_err().to_string()
    }

    #[test]
    fn proxies() {
        let p = Proxy::parse(" SOCKS5://bob:p%40ss@Proxy.Example:1080/x ").unwrap();
        assert_eq!(p.uri, "socks5h://bob:p%40ss@proxy.example:1080");
        assert_eq!((p.user.as_str(), p.password.as_str()), ("bob", "p@ss"));
        assert_eq!(
            Proxy::parse("10.55.0.2:7890").unwrap().uri,
            "socks5h://10.55.0.2:7890"
        );
        assert_eq!(
            Proxy::parse("https://bob:@h:1").unwrap().uri,
            "https://bob:@h:1"
        );
        assert_eq!(
            Proxy::parse("socks4://[2001:db8::1]:1").unwrap().uri,
            "socks4a://[2001:db8::1]:1"
        );
        for bad in [
            "http://h:1/$(id)",
            "http://h:1 x",
            "http://h:1\"",
            "http://h:1;x",
            "http://höst:1",
        ] {
            assert!(Proxy::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_remote_forward_ends_on_this_device() {
        assert_eq!(remote_forward(" 1080 ").unwrap(), "1080");
        assert_eq!(
            remote_forward("2222:127.0.0.1:22").unwrap(),
            "2222 127.0.0.1:22"
        );
        assert_eq!(
            remote_forward("127.0.0.1:2222  127.0.0.1:22").unwrap(),
            "2222 127.0.0.1:22"
        );
        for bad in [
            "",
            "0",
            "022",
            "123456",
            "22:",
            "22:10.0.0.1:22",
            "0.0.0.0:22",
            "22 127.0.0.1",
            "22: 127.0.0.1:22",
            "22:127.0.0.1:0",
            "22:127.0.0.1:22\nProxyCommand x",
        ] {
            assert!(
                why(remote_forward(bad)).starts_with("Invalid or unsafe SSH RemoteForward"),
                "{bad}"
            );
        }
        assert_eq!(
            why(remote_forward("70000")),
            "Invalid SSH RemoteForward port 70000"
        );
        assert_eq!(
            why(remote_forward("1:127.0.0.1:70000")),
            "Invalid SSH RemoteForward target port 70000"
        );
    }

    #[test]
    fn a_tailscale_key_keeps_its_case() {
        let ts = Tailscale::parse(
            "tailscale://tskey-auth-MixedCASE%2B/?routes=10.0.0.7/255.255.255.0,fd00::1/64",
        )
        .unwrap();
        assert_eq!(
            (ts.authkey.as_str(), ts.routes.as_str()),
            ("tskey-auth-MixedCASE+", "10.0.0.0/24,fd00::/64")
        );
        assert_eq!(Tailscale::parse("tskey-X").unwrap().routes, "auto");
        assert_eq!(
            why(Tailscale::parse("tailscale://k?routes=x")),
            "Invalid Tailscale route 'x'"
        );
        assert!(!why(Tailscale::parse("tailscale://[SECRET")).contains("SECRET"));
    }

    #[test]
    fn an_ssh_server() {
        let ssh = Ssh::parse("op@[2001:db8::88]:2200").unwrap();
        assert_eq!(ssh.uri(), "ssh://op@[2001:db8::88]:2200");
        assert_eq!(Ssh::parse("h.example").unwrap().port, 22);
        for bad in [
            "op@[2001:db8::88]:]200",
            "op@[2001:db8::88]200",
            "op@h:22x",
            "op@h:70000",
            "",
            "o p@h",
        ] {
            assert!(Ssh::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_yaml_file_gives_its_server() {
        let yaml = "socks5:\n  address: '::1'\n  port: 1080\n  username: 'o''b'\n  password: \"a:b\"\nmisc:\n  port: 9\n";
        assert_eq!(
            upstream_of_yaml(yaml).unwrap(),
            "socks5h://o%27b:a%3Ab@[::1]:1080"
        );
        assert_eq!(upstream_of_yaml("socks5:\n  address: a\n"), None);
        assert_eq!(upstream_of_yaml("port: 1\naddress: a\n"), None);
    }
}
