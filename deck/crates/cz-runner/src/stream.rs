//! Typed adapters over a tool's stdout lines.

use std::marker::PhantomData;

use serde::de::DeserializeOwned;

/// One JSON document per line (tshark `-T ek`, `ip -j` piped through, etc.).
/// Blank and unparsable lines are counted, not fatal.
pub struct JsonLinesReader<T> {
    pub parsed: u64,
    pub skipped: u64,
    _t: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Default for JsonLinesReader<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: DeserializeOwned> JsonLinesReader<T> {
    pub fn new() -> Self {
        Self { parsed: 0, skipped: 0, _t: PhantomData }
    }

    pub fn feed(&mut self, line: &str) -> Option<T> {
        let l = line.trim();
        if l.is_empty() {
            return None;
        }
        match serde_json::from_str::<T>(l) {
            Ok(v) => {
                self.parsed += 1;
                Some(v)
            }
            Err(_) => {
                self.skipped += 1;
                None
            }
        }
    }
}

/// A complete element cut out of a streaming XML document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmlFragment {
    pub name: String,
    pub xml: String,
}

/// Cuts complete `<name ...>...</name>` / `<name .../>` elements for the
/// configured names out of a stream fed in arbitrary chunks (nmap `-oX -`
/// prints `<host>` blocks and `<taskprogress/>` lines as the scan runs).
pub struct XmlIncrementalReader {
    names: Vec<String>,
    buf: String,
}

impl XmlIncrementalReader {
    pub fn new(names: &[&str]) -> Self {
        Self { names: names.iter().map(|s| s.to_string()).collect(), buf: String::new() }
    }

    /// Feed one line (a newline is re-added) and return completed fragments.
    pub fn feed_line(&mut self, line: &str) -> Vec<XmlFragment> {
        self.buf.push_str(line);
        self.buf.push('\n');
        self.drain()
    }

    /// Feed a raw chunk.
    pub fn feed(&mut self, chunk: &str) -> Vec<XmlFragment> {
        self.buf.push_str(chunk);
        self.drain()
    }

    fn find_start(&self, from: usize) -> Option<(usize, usize)> {
        // Earliest `<name` followed by a delimiter, over all names.
        let mut best: Option<(usize, usize)> = None;
        for (ni, n) in self.names.iter().enumerate() {
            let pat = format!("<{n}");
            let mut at = from;
            while let Some(p) = self.buf[at..].find(&pat) {
                let i = at + p;
                let after = self.buf[i + pat.len()..].chars().next();
                match after {
                    Some(c) if c.is_whitespace() || c == '>' || c == '/' => {
                        if best.is_none_or(|(b, _)| i < b) {
                            best = Some((i, ni));
                        }
                        break;
                    }
                    None => {
                        // Could still become a match: keep from here.
                        if best.is_none_or(|(b, _)| i < b) {
                            best = Some((i, usize::MAX));
                        }
                        break;
                    }
                    _ => at = i + pat.len(),
                }
            }
        }
        best
    }

    /// End of the tag starting at `i` (index after `>`), honouring quotes.
    fn tag_end(&self, i: usize) -> Option<usize> {
        let bytes = self.buf.as_bytes();
        let mut q: Option<u8> = None;
        for (k, &b) in bytes.iter().enumerate().skip(i) {
            match (q, b) {
                (Some(c), _) if b == c => q = None,
                (Some(_), _) => {}
                (None, b'"') | (None, b'\'') => q = Some(b),
                (None, b'>') => return Some(k + 1),
                _ => {}
            }
        }
        None
    }

    fn drain(&mut self) -> Vec<XmlFragment> {
        let mut out = Vec::new();
        let mut cursor = 0usize;
        loop {
            let Some((start, ni)) = self.find_start(cursor) else {
                // Nothing of interest; keep a short tail in case a tag name is split.
                let keep = self.buf.len().saturating_sub(64);
                let keep = (keep..=self.buf.len()).find(|&k| self.buf.is_char_boundary(k)).unwrap_or(self.buf.len());
                cursor = cursor.max(keep);
                break;
            };
            if ni == usize::MAX {
                cursor = start;
                break;
            }
            let name = self.names[ni].clone();
            let Some(open_end) = self.tag_end(start) else {
                cursor = start;
                break;
            };
            if self.buf[..open_end].ends_with("/>") {
                out.push(XmlFragment { name, xml: self.buf[start..open_end].to_string() });
                cursor = open_end;
                continue;
            }
            // Find the matching close, counting nested same-name opens.
            let open_pat = format!("<{name}");
            let close_pat = format!("</{name}>");
            let mut depth = 1usize;
            let mut at = open_end;
            let mut end = None;
            while depth > 0 {
                let next_close = self.buf[at..].find(&close_pat).map(|p| at + p);
                let next_open = self.buf[at..].find(&open_pat).map(|p| at + p).filter(|&o| {
                    self.buf[o + open_pat.len()..].chars().next().is_some_and(|c| c.is_whitespace() || c == '>')
                });
                match (next_open, next_close) {
                    (_, None) => break,
                    (Some(o), Some(c)) if o < c => {
                        depth += 1;
                        at = o + open_pat.len();
                    }
                    (_, Some(c)) => {
                        depth -= 1;
                        at = c + close_pat.len();
                        if depth == 0 {
                            end = Some(at);
                        }
                    }
                }
            }
            match end {
                Some(e) => {
                    out.push(XmlFragment { name, xml: self.buf[start..e].to_string() });
                    cursor = e;
                }
                None => {
                    cursor = start;
                    break;
                }
            }
        }
        self.buf.drain(..cursor);
        out
    }

    /// Bytes buffered waiting for an element to complete.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize, Debug, PartialEq)]
    struct Pkt {
        len: u32,
    }

    #[test]
    fn json_lines() {
        let mut r = JsonLinesReader::<Pkt>::new();
        assert_eq!(r.feed(r#"{"len": 60}"#), Some(Pkt { len: 60 }));
        assert_eq!(r.feed(""), None);
        assert_eq!(r.feed("{oops"), None);
        assert_eq!((r.parsed, r.skipped), (1, 1));
    }

    #[test]
    fn xml_fragments_across_chunks() {
        let doc = r#"<?xml version="1.0"?>
<nmaprun scanner="nmap">
<taskprogress task="ARP Ping Scan" time="1" percent="37.50" remaining="2"/>
<host starttime="1"><status state="up"/><address addr="10.0.20.1" addrtype="ipv4"/>
<ports><port protocol="tcp" portid="53"><state state="open"/></port></ports></host>
<hosthint><status state="up"/></hosthint>
<host><address addr="10.0.20.7" addrtype="ipv4"/></host>
<runstats><finished time="2" elapsed="1.5"/></runstats></nmaprun>
"#;
        // Feed in awkward 7-byte chunks.
        let mut r = XmlIncrementalReader::new(&["host", "taskprogress", "finished"]);
        let mut got = Vec::new();
        let bytes = doc.as_bytes();
        for chunk in bytes.chunks(7) {
            got.extend(r.feed(std::str::from_utf8(chunk).unwrap()));
        }
        let names: Vec<&str> = got.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["taskprogress", "host", "host", "finished"]);
        assert!(got[1].xml.starts_with("<host starttime"));
        assert!(got[1].xml.ends_with("</host>"));
        assert!(got[1].xml.contains("portid=\"53\""));
        assert!(!got.iter().any(|f| f.xml.contains("hosthint")));
        assert!(r.pending() < 128);
    }

    #[test]
    fn xml_by_lines_with_quotes() {
        let mut r = XmlIncrementalReader::new(&["host"]);
        assert!(r.feed_line(r#"<host comment="a > b">"#).is_empty());
        let f = r.feed_line("</host>");
        assert_eq!(f.len(), 1);
    }
}
