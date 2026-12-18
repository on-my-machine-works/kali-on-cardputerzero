//! Typed recent values and token extraction for Pivot.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Cidr,
    Ip,
    Fqdn,
    Mac,
    Bssid,
    Port,
    Uri,
    Serial,
    Text,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Cidr => "cidr",
            Kind::Ip => "ip",
            Kind::Fqdn => "fqdn",
            Kind::Mac => "mac",
            Kind::Bssid => "bssid",
            Kind::Port => "port",
            Kind::Uri => "uri",
            Kind::Serial => "serial",
            Kind::Text => "text",
        }
    }

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Ip | Self::Fqdn => "host",
            _ => self.as_str(),
        }
    }
}

/// The apps distinguish names from addresses. Both use "host" on the bus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Target {
    #[serde(serialize_with = "serialize_kind")]
    pub kind: Kind,
    pub value: String,
    #[serde(rename = "src")]
    pub source: String,
    #[serde(rename = "meta")]
    pub label: String,
    pub ts: u64,
}

fn serialize_kind<S: serde::Serializer>(kind: &Kind, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(kind.wire_name())
}

impl<'de> Deserialize<'de> for Target {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Entry {
            kind: String,
            value: String,
            #[serde(default, alias = "source")]
            src: String,
            #[serde(default, alias = "label")]
            meta: String,
            #[serde(default)]
            ts: u64,
        }
        let entry = Entry::deserialize(deserializer)?;
        let kind = match entry.kind.as_str() {
            "host" if entry.value.parse::<IpAddr>().is_ok() => Kind::Ip,
            "host" => Kind::Fqdn,
            other => Kind::deserialize(serde::de::value::StrDeserializer::<D::Error>::new(other))?,
        };
        Ok(Self {
            kind,
            value: entry.value,
            source: entry.src,
            label: entry.meta,
            ts: entry.ts,
        })
    }
}

impl Target {
    pub fn new(
        kind: Kind,
        value: impl Into<String>,
        source: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        let mut t = Self {
            kind,
            value: value.into(),
            source: source.into(),
            label: label.into(),
            ts: crate::time::now_unix(),
        };
        t.value = normalize(kind, &t.value);
        t
    }

    /// Classify `value` and build a target, or `None` when it is not one.
    pub fn parse(value: &str, source: &str, label: &str) -> Option<Self> {
        let v = value.trim();
        classify(v).map(|k| Self::new(k, v, source, label))
    }

    /// Only network identifiers are case-insensitive. URL paths and text are opaque.
    pub fn key(&self) -> (Kind, String) {
        let value = match self.kind {
            Kind::Uri | Kind::Serial | Kind::Text => self.value.clone(),
            _ => self.value.to_ascii_lowercase(),
        };
        (self.kind, value)
    }

    /// For CIDR targets, a host inside it is not the same target; for IP
    /// targets, the containing /24 is handy for scans.
    pub fn host_ip(&self) -> Option<IpAddr> {
        match self.kind {
            Kind::Ip => self.value.parse().ok(),
            _ => None,
        }
    }
}

fn normalize(kind: Kind, v: &str) -> String {
    if kind == Kind::Text {
        return v.to_owned();
    }
    let v = v.trim();
    match kind {
        Kind::Fqdn => v.trim_end_matches('.').to_ascii_lowercase(),
        Kind::Mac | Kind::Bssid => v.replace('-', ":").to_ascii_lowercase(),
        Kind::Port | Kind::Uri | Kind::Serial | Kind::Text => v.to_owned(),
        Kind::Ip => v
            .parse::<IpAddr>()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|_| v.to_string()),
        Kind::Cidr => match v.split_once('/') {
            Some((a, p)) => match (a.parse::<IpAddr>(), p.parse::<u8>()) {
                (Ok(IpAddr::V4(a)), Ok(p)) if p <= 32 => {
                    let mask: u32 = if p == 0 { 0 } else { u32::MAX << (32 - p) };
                    format!("{}/{p}", Ipv4Addr::from(u32::from(a) & mask))
                }
                (Ok(a), Ok(p)) => format!("{a}/{p}"),
                _ => v.to_string(),
            },
            None => v.to_string(),
        },
    }
}

fn is_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    parts.len() == 6 && parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn is_cidr(s: &str) -> bool {
    match s.split_once('/') {
        Some((a, p)) => match (a.parse::<IpAddr>(), p.parse::<u8>()) {
            (Ok(IpAddr::V4(_)), Ok(p)) => p <= 32,
            (Ok(IpAddr::V6(_)), Ok(p)) => p <= 128,
            _ => false,
        },
        None => false,
    }
}

/// Hostname syntax (labels of [A-Za-z0-9_-], 1..63 chars, no leading/trailing
/// hyphen). `need_dot` demands at least two labels and an alphabetic TLD,
/// which is what token extraction from free text needs.
pub fn is_hostname(s: &str, need_dot: bool) -> bool {
    let s = s.trim_end_matches('.');
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = s.split('.').collect();
    if need_dot && labels.len() < 2 {
        return false;
    }
    let ok = labels.iter().all(|l| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    if !ok {
        return false;
    }
    let tld = labels.last().unwrap();
    // All-numeric strings are IPs (or junk), never hostnames.
    if !tld.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    !need_dot || tld.chars().all(|c| c.is_ascii_alphabetic())
}

/// What kind of target a typed string is.
pub fn classify(s: &str) -> Option<Kind> {
    let s = s.trim();
    if s.is_empty() {
        None
    } else if is_cidr(s) {
        Some(Kind::Cidr)
    } else if s.parse::<IpAddr>().is_ok() {
        Some(Kind::Ip)
    } else if is_mac(s) {
        Some(Kind::Mac)
    } else if is_hostname(s, false) {
        Some(Kind::Fqdn)
    } else {
        None
    }
}

/// Every IP / CIDR / MAC / FQDN token in free text (dig answers, HTTP headers,
/// TLS SANs...), in order of appearance, deduplicated. This is what `[7] Pivot`
/// offers for a selected line.
pub fn extract(text: &str) -> Vec<(Kind, String)> {
    let mut out: Vec<(Kind, String)> = Vec::new();
    let is_sep = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '/' | '-' | '_' | '*'));
    let kind_of = |tok: &str| -> Option<Kind> {
        if is_cidr(tok) {
            Some(Kind::Cidr)
        } else if tok.parse::<IpAddr>().is_ok() && (tok.contains('.') || tok.matches(':').count() >= 2) {
            Some(Kind::Ip)
        } else if is_mac(tok) {
            Some(Kind::Mac)
        } else if is_hostname(tok, true) {
            Some(Kind::Fqdn)
        } else {
            None
        }
    };
    let clean = |raw: &str| -> String {
        let tok = raw.trim_matches(|c: char| matches!(c, '.' | ':' | '-' | '/' | '*'));
        tok.strip_prefix("*.").unwrap_or(tok).trim_start_matches('.').to_string()
    };
    for raw in text.split(is_sep) {
        let tok = clean(raw);
        if tok.len() < 3 {
            continue;
        }
        let mut found: Vec<(Kind, String)> = Vec::new();
        if let Some(k) = kind_of(&tok) {
            found.push((k, tok.clone()));
        } else if tok.contains(':') {
            // "DNS:*.example.org", "host:port", "Location:https"...
            for part in tok.split(':') {
                let part = clean(part);
                if part.len() >= 3 {
                    if let Some(k) = kind_of(&part) {
                        found.push((k, part));
                    }
                }
            }
        }
        for (k, v) in found {
            let v = normalize(k, &v);
            if !out.iter().any(|(ok, ov)| *ok == k && ov.eq_ignore_ascii_case(&v)) {
                out.push((k, v));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_kinds() {
        assert_eq!(classify("10.0.20.0/24"), Some(Kind::Cidr));
        assert_eq!(classify("10.0.20.1"), Some(Kind::Ip));
        assert_eq!(classify("2606:2800:21f::"), Some(Kind::Ip));
        assert_eq!(classify("fe80::/64"), Some(Kind::Cidr));
        assert_eq!(classify("intranet.lan"), Some(Kind::Fqdn));
        assert_eq!(classify("_dmarc.example.com."), Some(Kind::Fqdn));
        assert_eq!(classify("router"), Some(Kind::Fqdn));
        assert_eq!(classify("00:1A:2b:3c:4d:5e"), Some(Kind::Mac));
        assert_eq!(classify("10.0.20.0/33"), None);
        assert_eq!(classify("999.1.1.1"), None);
        assert_eq!(classify("bad host"), None);
        assert_eq!(classify(""), None);
    }

    #[test]
    fn normalization() {
        assert_eq!(Target::parse("10.0.20.77/24", "t", "").unwrap().value, "10.0.20.0/24");
        assert_eq!(Target::parse("Intranet.LAN.", "t", "").unwrap().value, "intranet.lan");
        assert_eq!(Target::parse("00-1A-2B-3C-4D-5E", "t", "").unwrap().value, "00:1a:2b:3c:4d:5e");
    }

    #[test]
    fn extract_tokens() {
        let t = "api.example.com. 300 IN A 93.184.215.14 ; via 10.0.0.0/8 mac 00:11:22:33:44:55 DNS:*.example.org";
        let got = extract(t);
        assert_eq!(
            got,
            vec![
                (Kind::Fqdn, "api.example.com".into()),
                (Kind::Ip, "93.184.215.14".into()),
                (Kind::Cidr, "10.0.0.0/8".into()),
                (Kind::Mac, "00:11:22:33:44:55".into()),
                (Kind::Fqdn, "example.org".into()),
            ]
        );
        assert!(extract("TTL 300 IN A").is_empty());
        assert_eq!(extract("2606:2800:21f:cb07:6820:80da:af6b:8b2c"), vec![(Kind::Ip, "2606:2800:21f:cb07:6820:80da:af6b:8b2c".into())]);
    }
}
