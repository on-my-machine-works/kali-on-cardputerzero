//! A tiny DOM for XML fragments (nmap `<host>` blocks are a few KiB).

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XmlNode {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<XmlNode>,
    pub text: String,
}

/// Decode the five predefined entities and numeric references.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';') else {
            break;
        };
        let ent = &rest[1..j];
        let rep = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match rep {
            Some(c) => {
                out.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn node_of(e: &BytesStart) -> XmlNode {
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let attrs = e
        .attributes()
        .flatten()
        .map(|a| {
            let k = String::from_utf8_lossy(a.key.as_ref()).into_owned();
            let v = unescape(&String::from_utf8_lossy(&a.value));
            (k, v)
        })
        .collect();
    XmlNode { name, attrs, children: Vec::new(), text: String::new() }
}

impl XmlNode {
    /// Parse one element (and its subtree). Text is entity-decoded.
    pub fn parse(xml: &str) -> Option<XmlNode> {
        let mut reader = Reader::from_str(xml);
        let mut stack: Vec<XmlNode> = Vec::new();
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) => stack.push(node_of(&e)),
                Ok(Event::Empty(e)) => {
                    let n = node_of(&e);
                    match stack.last_mut() {
                        Some(p) => p.children.push(n),
                        None => return Some(n),
                    }
                }
                Ok(Event::End(_)) => {
                    let n = stack.pop()?;
                    match stack.last_mut() {
                        Some(p) => p.children.push(n),
                        None => return Some(n),
                    }
                }
                Ok(Event::Text(t)) => {
                    if let Some(p) = stack.last_mut() {
                        p.text.push_str(&unescape(&String::from_utf8_lossy(&t)));
                    }
                }
                Ok(Event::CData(t)) => {
                    if let Some(p) = stack.last_mut() {
                        p.text.push_str(&String::from_utf8_lossy(&t));
                    }
                }
                Ok(Event::Eof) => return stack.into_iter().next(),
                Err(_) => return None,
                _ => {}
            }
        }
    }

    pub fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Depth-first search for descendants named `name`.
    pub fn descendants<'a>(&'a self, name: &str) -> Vec<&'a XmlNode> {
        let mut out = Vec::new();
        fn walk<'a>(n: &'a XmlNode, name: &str, out: &mut Vec<&'a XmlNode>) {
            for c in &n.children {
                if c.name == name {
                    out.push(c);
                }
                walk(c, name, out);
            }
        }
        walk(self, name, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_nmap_host() {
        let x = r#"<host><status state="up" reason="arp-response"/>
<address addr="10.0.20.1" addrtype="ipv4"/><address addr="00:11:22:33:44:55" addrtype="mac" vendor="Cisco &amp; Co"/>
<hostnames><hostname name="gw.lan" type="PTR"/></hostnames>
<ports><port protocol="tcp" portid="53"><state state="open"/><service name="domain" product="dnsmasq" version="2.89"/></port></ports></host>"#;
        let n = XmlNode::parse(x).unwrap();
        assert_eq!(n.name, "host");
        let addrs: Vec<_> = n.children_named("address").collect();
        assert_eq!(addrs[1].attr("vendor"), Some("Cisco & Co"));
        assert_eq!(n.descendants("hostname")[0].attr("name"), Some("gw.lan"));
        assert_eq!(n.descendants("service")[0].attr("version"), Some("2.89"));
        assert_eq!(XmlNode::parse(r#"<taskprogress percent="37.5"/>"#).unwrap().attr("percent"), Some("37.5"));
        assert_eq!(unescape("a&lt;b&#65;&#x42;&bogus;"), "a<bAB&bogus;");
    }
}
