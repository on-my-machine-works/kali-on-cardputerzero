//! Splits an address like Python's `urllib.parse`, and hides the secrets in it.

use std::fmt::Write as _;

use super::error::{refused, Result};
use super::net::address;
use super::text::{is_digits, quoted};

/// The text after the `:` is not a port number.
#[derive(Debug, PartialEq, Eq)]
pub struct NotAPort;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uri {
    /// In lower case.
    pub scheme: String,
    netloc: String,
    pub query: String,
    pub fragment: String,
}

impl Uri {
    /// `None` when brackets, or a host in brackets, are wrong.
    pub fn parse(text: &str) -> Option<Uri> {
        let text: String = text
            .trim_start_matches(|c| c <= ' ')
            .chars()
            .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
            .collect();
        let mut rest = text.as_str();
        let mut uri = Uri::default();
        if let Some((scheme, after)) = rest.split_once(':') {
            let letter = |c: char| c.is_ascii_alphabetic();
            if scheme.starts_with(letter)
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            {
                uri.scheme = scheme.to_ascii_lowercase();
                rest = after;
            }
        }
        if let Some(after) = rest.strip_prefix("//") {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            uri.netloc = after[..end].to_string();
            rest = &after[end..];
            uri.check_host()?;
        }
        if let Some((before, fragment)) = rest.split_once('#') {
            uri.fragment = fragment.to_string();
            rest = before;
        }
        if let Some((_, query)) = rest.split_once('?') {
            uri.query = query.to_string();
        }
        Some(uri)
    }

    /// Names outside ASCII are refused, because nothing here turns them into `xn--` names.
    fn check_host(&self) -> Option<()> {
        let (open, close) = (self.netloc.contains('['), self.netloc.contains(']'));
        if open != close {
            return None;
        }
        let host = self.host_and_port();
        if open {
            let inner = host.strip_prefix('[')?;
            let (ip, port) = inner.split_once(']')?;
            if !(port.is_empty() || port.starts_with(':')) || !address(ip)?.is_ipv6() {
                return None;
            }
        }
        host.is_ascii().then_some(())
    }

    fn host_and_port(&self) -> &str {
        self.netloc.rsplit('@').next().unwrap_or_default()
    }

    fn user_info(&self) -> Option<&str> {
        self.netloc.rsplit_once('@').map(|(user, _)| user)
    }

    /// The part before the first `:`, not decoded.
    pub fn user(&self) -> &str {
        let info = self.user_info().unwrap_or_default();
        info.split_once(':').map_or(info, |(user, _)| user)
    }

    pub fn password(&self) -> Option<&str> {
        self.user_info()?
            .split_once(':')
            .map(|(_, password)| password)
    }

    /// In lower case, and without brackets.
    pub fn host(&self) -> String {
        let host = self.host_and_port();
        let host = match host.strip_prefix('[') {
            Some(inner) => inner.split(']').next(),
            None => host.split(':').next(),
        };
        let host = host.unwrap_or_default();
        match host.split_once('%') {
            Some((ip, zone)) => format!("{}%{zone}", ip.to_ascii_lowercase()),
            None => host.to_ascii_lowercase(),
        }
    }

    /// `Ok(None)` without a port.
    pub fn port(&self) -> Result<Option<u16>, NotAPort> {
        let host = self.host_and_port();
        let after = match host.strip_prefix('[') {
            Some(inner) => inner.split_once(']').map_or("", |(_, after)| after),
            None => host,
        };
        match after.split_once(':') {
            None | Some((_, "")) => Ok(None),
            Some((_, port)) if is_digits(port) => port.parse().map(Some).map_err(|_| NotAPort),
            Some(_) => Err(NotAPort),
        }
    }
}

/// An address that an error calls `what`.
pub fn split(text: &str, what: &str) -> Result<Uri> {
    match Uri::parse(text) {
        Some(uri) => Ok(uri),
        None => refused(format!("Invalid {what}: {}", quoted(&redact(text)))),
    }
}

/// `host:port`, with brackets around an IPv6 host.
pub fn host_port(host: &str, port: impl std::fmt::Display) -> String {
    format!("{}:{port}", bracketed(host))
}

pub fn bracketed(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

pub fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |b: Option<&u8>| b.and_then(|b| char::from(*b).to_digit(16)).map(|d| d as u8);
    let (mut out, mut at) = (Vec::with_capacity(bytes.len()), 0);
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| Some(hex(bytes.get(at + 1))? << 4 | hex(bytes.get(at + 2))?))
            .flatten();
        out.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Escapes all but letters, digits, `_.-~` and the characters in `keep`.
pub fn quote(text: &str, keep: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        let c = char::from(b);
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) || keep.contains(c) {
            out.push(c);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// The parameters of a query, without the empty ones.
pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(text: &str) -> Query {
        let decode = |s: &str| unquote(&s.replace('+', " "));
        let pair = |field: &str| {
            let (name, value) = field.split_once('=')?;
            (!value.is_empty()).then(|| (decode(name), decode(value)))
        };
        Query(text.split('&').filter_map(pair).collect())
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.0
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.all(name).next().is_some()
    }

    /// The first value of a name. Apps do not agree on upper and lower case in names.
    pub fn first(&self, name: &str) -> Option<&str> {
        let find = |same: &dyn Fn(&str) -> bool| self.0.iter().find(|(n, _)| same(n));
        let found = find(&|n| n == name);
        let found = found.or_else(|| find(&|n| n.to_lowercase() == name.to_lowercase()));
        found.map(|(_, value)| value.as_str())
    }

    pub fn is_on(&self, names: [&str; 2]) -> bool {
        let value = names
            .iter()
            .find_map(|name| self.first(name))
            .unwrap_or_default();
        matches!(value.to_lowercase().as_str(), "1" | "true" | "yes")
    }
}

/// After any other scheme, text without `@` can be the secret itself: `trojan://PASSWORD`.
const SCHEMES_WITH_A_BARE_HOST: [&str; 11] = [
    "http", "https", "socks4", "socks4a", "socks5", "socks5h", "ssh", "ligolo", "wg", "tor",
    "sing-box",
];

/// Keeps only what is surely an address: errors, the panel and `state.json` show this text.
pub fn redact(uri: &str) -> String {
    if uri.starts_with("tskey-") {
        return "tailscale://***".into();
    }
    let (scheme, sep, rest) = match uri.split_once("://") {
        Some((scheme, rest)) => (scheme, "://", rest),
        None => ("", "", uri),
    };
    let is_scheme = scheme.len() <= 32
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c));
    if !sep.is_empty() && !is_scheme {
        return "***".into();
    }
    let (netloc, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (at, host) = match netloc.rsplit_once('@') {
        Some((_, host)) => ("***@", host),
        None => ("", netloc),
    };
    let bare_host = sep.is_empty()
        || !at.is_empty()
        || SCHEMES_WITH_A_BARE_HOST.contains(&scheme.to_lowercase().as_str());
    if path.contains('@') || !is_host_and_port(host) || !bare_host {
        return format!("{scheme}{sep}***");
    }
    format!("{scheme}{sep}{at}{host}")
}

fn is_host_and_port(text: &str) -> bool {
    let allowed = |text: &str, extra: &str| {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    let after = match text.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((host, after)) if !host.is_empty() && allowed(host, ":.%_-") => after,
            _ => return false,
        },
        None => {
            let (host, after) = text.split_at(text.find(':').unwrap_or(text.len()));
            if !allowed(host, "_.-") {
                return false;
            }
            after
        }
    };
    match after.strip_prefix(':') {
        Some(port) => port.is_empty() || is_digits(port),
        None => after.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_split_like_in_python() {
        let uri = Uri::parse("  Socks5://Bob:p%40s:s@Proxy.Example:1080/a?b=1&c#d?e").unwrap();
        assert_eq!(uri.scheme, "socks5");
        assert_eq!((uri.user(), uri.password()), ("Bob", Some("p%40s:s")));
        assert_eq!(
            (uri.host().as_str(), uri.port()),
            ("proxy.example", Ok(Some(1080)))
        );
        assert_eq!(
            (uri.query.as_str(), uri.fragment.as_str()),
            ("b=1&c", "d?e")
        );

        let uri = Uri::parse("wg://[2001:DB8::1%Eth0]:51820").unwrap();
        assert_eq!(
            (uri.host().as_str(), uri.port()),
            ("2001:db8::1%Eth0", Ok(Some(51820)))
        );
        assert_eq!((uri.user(), uri.password()), ("", None));

        let uri = Uri::parse("ssh://a@b@host").unwrap();
        assert_eq!(
            (uri.user(), uri.host().as_str(), uri.port()),
            ("a@b", "host", Ok(None))
        );
        assert_eq!(Uri::parse("ssh://host:").unwrap().port(), Ok(None));
        for bad in [
            "ssh://host:x",
            "ssh://host:65536",
            "ssh://host:-1",
            "ssh://host:1:2",
        ] {
            assert_eq!(Uri::parse(bad).unwrap().port(), Err(NotAPort), "{bad}");
        }
        for bad in [
            "a://[::1",
            "a://::1]",
            "a://x[::1]",
            "a://[::1]x",
            "a://[1.2.3.4]",
            "a://[x]",
            "a://höst:1",
            "a://u:p@[::1",
            "a://]::1[",
        ] {
            assert_eq!(Uri::parse(bad), None, "{bad}");
        }
        assert!(Uri::parse("a://ü:pässword@host:1").is_some());
    }

    #[test]
    fn a_query_follows_python() {
        let q = Query::parse("a=1&a=2&b=&c&serviceName=svc+name%2B&=x&PBK=k&d=e=f");
        assert_eq!(q.all("a").collect::<Vec<_>>(), ["1", "2"]);
        assert!(!q.has("b") && !q.has("c"));
        assert_eq!(q.first("servicename"), Some("svc name+"));
        assert_eq!(q.first("pbk"), Some("k"));
        assert_eq!(q.first("d"), Some("e=f"));
        assert!(Query::parse("Insecure=TRUE").is_on(["insecure", "x"]));
        assert!(!Query::parse("insecure=2").is_on(["insecure", "x"]));
    }

    #[test]
    fn quoting() {
        assert_eq!(unquote("a%2Fb%zz%4%C3%A9%ff%"), "a/b%zz%4é\u{fffd}%");
        assert_eq!(unquote("%2540"), "%40", "one level only");
        assert_eq!(quote("a/b c~é@", ""), "a%2Fb%20c~%C3%A9%40");
        assert_eq!(quote("10.0.0.0/8,x", "/"), "10.0.0.0/8%2Cx");
    }

    #[test]
    fn only_a_sure_address_is_shown() {
        for (uri, want) in [
            ("", ""),
            (
                "socks5://bob:pw@h.example:1080/x?y",
                "socks5://***@h.example:1080",
            ),
            ("socks5://h.example:1080#x", "socks5://h.example:1080"),
            ("wg://[2001:db8::1]:51820", "wg://[2001:db8::1]:51820"),
            ("h.example:22", "h.example:22"),
            ("bob@h", "***@h"),
            ("bob:pw@h", "***@h"),
            ("tskey-auth-SECRET", "tailscale://***"),
            ("tailscale://tskey-auth-SECRET", "tailscale://***"),
            ("trojan://SECRET", "trojan://***"),
            ("Trojan://pw@h:1", "Trojan://***@h:1"),
            ("vmess://BASE64==", "vmess://***"),
            ("socks5://u:p/w@h:1", "socks5://***"),
            ("socks5://u:pw", "socks5://***"),
            ("SOCKS5://h", "SOCKS5://h"),
            ("my secret://x", "***"),
            ("1a://h", "***"),
            ("ssh://[::1", "ssh://***"),
            ("ssh://[]", "ssh://***"),
        ] {
            assert_eq!(redact(uri), want, "{uri}");
        }
    }
}
