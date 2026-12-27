//! Per-profile IP settings. A draft never writes to NetworkManager until Apply.
#[cfg(test)]
mod tests;

use super::form::{self, Action, Form, Input};
use super::trial::{How, Trial};
use super::{DetailView, Details};
use crate::FlipperKey as Key;
use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V4,
    V6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Address,
    Prefix,
    Gateway,
    Dns1,
    Dns2,
}

impl Field {
    pub fn label(self, v: Version) -> &'static str {
        match self {
            Self::Address => "IP Address",
            Self::Prefix if v == Version::V4 => "Subnet Mask",
            Self::Prefix => "Prefix Length",
            Self::Gateway => "Gateway",
            Self::Dns1 => "DNS 1",
            Self::Dns2 => "DNS 2",
        }
    }

    pub fn example(self, v: Version) -> &'static str {
        match (self, v) {
            (Self::Address, Version::V4) => "192.168.1.20",
            (Self::Address, Version::V6) => "2001:db8::20",
            (Self::Prefix, Version::V4) => "255.255.255.0",
            (Self::Prefix, Version::V6) => "64",
            (Self::Gateway, Version::V4) => "192.168.1.1",
            (Self::Gateway, Version::V6) => "fe80::1",
            (Self::Dns1, Version::V4) => "1.1.1.1",
            (Self::Dns1, Version::V6) => "2606:4700:4700::1111",
            (Self::Dns2, Version::V4) => "1.0.0.1",
            (Self::Dns2, Version::V6) => "2606:4700:4700::1001",
        }
    }

    pub fn hint(self, v: Version) -> &'static str {
        match self {
            Self::Address if v == Version::V4 => "IPv4 address, no mask.",
            Self::Address => "IPv6 address, no prefix.",
            Self::Prefix if v == Version::V4 => "Mask or prefix (1-32).",
            Self::Prefix => "Prefix 1-128, usually 64.",
            Self::Gateway => "Blank for no gateway.",
            Self::Dns1 => "Blank for no DNS.",
            Self::Dns2 => "Optional second DNS.",
        }
    }

    pub fn warning(self, v: Version, s: &str) -> &'static str {
        let s = s.trim();
        if self == Self::Prefix {
            return if prefix(v, s).is_some() {
                ""
            } else if v == Version::V4 {
                "Use a subnet mask or 1-32"
            } else {
                "Use a prefix from 1 to 128"
            };
        }
        if s.is_empty() && self != Self::Address {
            return "";
        }
        match s.parse::<IpAddr>() {
            Ok(ip)
                if ip.is_ipv4() == (v == Version::V4)
                    && !ip.is_unspecified()
                    && !ip.is_multicast()
                    && ip != IpAddr::V4(Ipv4Addr::BROADCAST) =>
            {
                ""
            }
            _ if v == Version::V4 => "Enter a valid IPv4 address",
            _ => "Enter a valid IPv6 address",
        }
    }
}

fn prefix(v: Version, s: &str) -> Option<u8> {
    let n = if v == Version::V4 && s.contains('.') {
        let mask = u32::from(s.parse::<Ipv4Addr>().ok()?);
        if mask.leading_ones() + mask.trailing_zeros() != 32 {
            return None;
        }
        mask.leading_ones() as u8
    } else {
        s.parse::<u8>().ok()?
    };
    (n > 0 && n <= if v == Version::V4 { 32 } else { 128 }).then_some(n)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Method {
    Auto,
    Manual,
    LinkLocal,
    Disabled,
}
impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::LinkLocal => "link-local",
            Self::Disabled => "disabled",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Manual => "Manual",
            Self::LinkLocal => "Link-Local",
            Self::Disabled => "Disabled",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Row {
    Method,
    Input(Field),
}

pub struct Editor {
    version: Version,
    method: Method,
    initial: Method,
    other_disabled: bool,
    fields: [String; 5],
    old_dns: [String; 2],
    selected: usize,
    trial: Trial,
}

impl Editor {
    pub fn open(
        details: &Details,
        version: Version,
        was_active: bool,
    ) -> Result<Self, &'static str> {
        let (f, other) = match version {
            Version::V4 => (&details.ipv4, &details.ipv6),
            Version::V6 => (&details.ipv6, &details.ipv4),
        };
        let method = match f.method.as_str() {
            "auto" => Method::Auto,
            "manual" => Method::Manual,
            "link-local" if version == Version::V6 => Method::LinkLocal,
            "disabled" => Method::Disabled,
            "shared" => return Err("Net Sharing uses this port"),
            _ => return Err("Use nmcli for this IP method"),
        };
        // Avoid silently dropping extra static addresses or DNS entries.
        let dns: Vec<_> = f.dns.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        if dns.len() > 2
            || f.configured.contains(',')
            || (method == Method::Auto && !f.configured.is_empty())
        {
            return Err("Use nmcli for this advanced profile");
        }
        let dns1 = dns.first().copied().unwrap_or("").to_owned();
        let dns2 = dns.get(1).copied().unwrap_or("").to_owned();
        let (addr, bits) = f
            .configured
            .split_once('/')
            .unwrap_or(("", if version == Version::V4 { "24" } else { "64" }));
        let mask = if version == Version::V4 {
            let n = prefix(version, bits).ok_or("Invalid saved subnet")?;
            Ipv4Addr::from(u32::MAX << (32 - n)).to_string()
        } else {
            bits.to_owned()
        };
        Ok(Self {
            version,
            method,
            initial: method,
            other_disabled: other.method == "disabled",
            old_dns: [dns1.clone(), dns2.clone()],
            fields: [addr.to_owned(), mask, f.gateway.clone(), dns1, dns2],
            selected: 0,
            trial: Trial::new(details, was_active),
        })
    }

    fn rows(&self) -> &'static [Row] {
        use Field::*;
        match self.method {
            Method::Manual => &[
                Row::Method,
                Row::Input(Address),
                Row::Input(Prefix),
                Row::Input(Gateway),
                Row::Input(Dns1),
                Row::Input(Dns2),
            ],
            Method::Auto => &[Row::Method, Row::Input(Dns1), Row::Input(Dns2)],
            _ => &[Row::Method],
        }
    }

    fn settings(&self) -> Result<Vec<String>, String> {
        let name = if self.version == Version::V4 { "ipv4" } else { "ipv6" };
        if self.method == Method::Disabled && self.other_disabled {
            return Err("Keep IPv4 or IPv6 enabled".into());
        }
        let mut args = Vec::new();
        let mut put = |key: &str, value: &str| {
            args.push(format!("{name}.{key}"));
            args.push(value.to_string());
        };
        let [address, mask, gateway, dns1, dns2] = &self.fields;
        let manual = self.method == Method::Manual;
        let allow_dns = manual || self.method == Method::Auto;
        for row in self.rows() {
            if let Row::Input(field) = row {
                let warning = field.warning(self.version, &self.fields[*field as usize]);
                if !warning.is_empty() {
                    return Err(format!("{}: {warning}", field.label(self.version)));
                }
            }
        }
        put("method", self.method.name());
        if manual {
            let n = prefix(self.version, mask).ok_or("Invalid prefix")?;
            put("addresses", &format!("{address}/{n}"));
            put("gateway", gateway);
        } else if self.method != self.initial {
            put("gateway", "");
            put("addresses", "");
        }
        if !allow_dns || self.initial != self.method || self.fields[3..] != self.old_dns {
            if allow_dns && dns1.is_empty() && !dns2.is_empty() {
                return Err("Enter DNS 1 first".into());
            }
            let dns = if allow_dns {
                [dns1, dns2]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                String::new()
            };
            put("dns", &dns);
            put("ignore-auto-dns", if !dns.is_empty() && !manual { "yes" } else { "no" });
        }
        Ok(args)
    }
}

impl Form for Editor {
    fn title(&self) -> &'static str {
        match self.version {
            Version::V4 => "IPv4 Settings",
            Version::V6 => "IPv6 Settings",
        }
    }

    fn view(&self) -> DetailView {
        let row = |row: &Row| match row {
            Row::Method => form::choice("Method", self.method.label()),
            Row::Input(f) => {
                let empty = match f {
                    Field::Address => "Required",
                    Field::Dns1 if self.method == Method::Auto => "Automatic",
                    _ => "Optional",
                };
                form::input(f.label(self.version), &self.fields[*f as usize], empty)
            }
        };
        form::place(self.rows().iter().map(row).collect())
    }

    fn selected(&self) -> i32 {
        self.selected as i32
    }

    fn set(&mut self, input: Input, value: String) {
        if let Input::Ip(field, _) = input {
            self.fields[field as usize] = value.trim().to_string();
        }
    }

    fn key(&mut self, key: Key) -> Action {
        if self.trial.key(key) {
            return Action::Stay;
        }
        let rows = self.rows();
        self.selected = form::step(key, self.selected, rows.len());
        match key {
            Key::Back | Key::Escape => return Action::Cancel,
            Key::Left | Key::Right | Key::Ok if self.selected == 0 => {
                let methods: &[_] = if self.version == Version::V4 {
                    &[Method::Auto, Method::Manual, Method::Disabled]
                } else {
                    &[Method::Auto, Method::Manual, Method::LinkLocal, Method::Disabled]
                };
                let i = methods.iter().position(|m| *m == self.method).unwrap();
                self.method = methods
                    [(i + if key == Key::Left { methods.len() - 1 } else { 1 }) % methods.len()];
            }
            Key::Ok => {
                if let Row::Input(f) = rows[self.selected] {
                    let value = self.fields[f as usize].clone();
                    return Action::Type(Input::Ip(f, self.version), value);
                }
            }
            Key::Run => {
                return match self.settings() {
                    Ok(settings) => self.trial.start(How::Live, settings),
                    Err(message) => Action::Message(message),
                }
            }
            _ => {}
        }
        Action::Stay
    }

    fn trial(&self) -> &Trial {
        &self.trial
    }

    fn trial_mut(&mut self) -> &mut Trial {
        &mut self.trial
    }
}
