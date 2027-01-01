//! Pure parsers for dig, mtr --raw, curl -sSIL and openssl output.

use std::collections::BTreeMap;

use serde::Serialize;

/// Record types the DNS view asks for, in display order.
pub const DNS_TYPES: [&str; 7] = ["A", "AAAA", "CNAME", "MX", "NS", "TXT", "SOA"];

/// One answer-section record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DnsRecord {
    pub name: String,
    pub ttl: u32,
    pub rtype: String,
    pub data: String,
}

/// Everything one (multi-query) dig run printed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DnsResult {
    pub records: Vec<DnsRecord>,
    /// Per-query `status:` values from `+comments` (NOERROR, NXDOMAIN, ...).
    pub statuses: Vec<String>,
    /// Per-query `Query time` in ms.
    pub query_ms: Vec<u32>,
    /// `;; SERVER:` address (without `#53(...)`).
    pub server: Option<String>,
    /// A dig-level failure (timeout, unreachable server).
    pub error: Option<String>,
}

impl DnsResult {
    /// The status to show: the first non-NOERROR status, else NOERROR.
    pub fn status(&self) -> &str {
        self.statuses.iter().find(|s| s.as_str() != "NOERROR").or(self.statuses.first()).map(String::as_str).unwrap_or("")
    }

    /// Slowest query of the run (what the user waited for).
    pub fn latency_ms(&self) -> Option<u32> {
        self.query_ms.iter().copied().max()
    }
}

/// Split off `n` whitespace-separated fields and return them plus the rest
/// of the line verbatim (TXT data keeps its inner spacing).
fn fields(line: &str, n: usize) -> Option<(Vec<&str>, &str)> {
    let mut out = Vec::with_capacity(n);
    let mut rest = line.trim_start();
    for _ in 0..n {
        let end = rest.find(char::is_whitespace)?;
        out.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    Some((out, rest.trim_end()))
}

/// Parse `dig +noall +answer +comments +stats +ttlid` output (one or many queries).
pub fn parse_dig(text: &str) -> DnsResult {
    let mut r = DnsResult::default();
    let mut fatal: Option<&str> = None;
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Some(c) = l.strip_prefix(";;") {
            let c = c.trim();
            if let Some(i) = c.find("status:") {
                let s = c[i + 7..].trim_start();
                let s = s.split(|ch: char| ch == ',' || ch.is_whitespace()).next().unwrap_or("");
                if !s.is_empty() {
                    r.statuses.push(s.to_string());
                }
            } else if let Some(t) = c.strip_prefix("Query time:") {
                if let Some(ms) = t.split_whitespace().next().and_then(|v| v.parse().ok()) {
                    r.query_ms.push(ms);
                }
            } else if let Some(s) = c.strip_prefix("SERVER:") {
                let s = s.trim();
                let addr = s.split('#').next().unwrap_or(s).trim();
                if !addr.is_empty() {
                    r.server = Some(addr.to_string());
                }
            } else if c.contains("no servers could be reached") || c.contains("connection timed out") {
                fatal = Some("timed out: no servers reached");
            } else if c.contains("communications error") && fatal.is_none() {
                // dig retries after this; it only matters if no answer came.
                fatal = Some("communications error");
            }
            continue;
        }
        if l.starts_with(';') {
            continue;
        }
        let Some((f, data)) = fields(l, 4) else { continue };
        let Ok(ttl) = f[1].parse::<u32>() else { continue };
        let rtype = f[3].to_string();
        r.records.push(DnsRecord { name: f[0].trim_end_matches('.').to_string(), ttl, rtype, data: data.to_string() });
    }
    if r.statuses.is_empty() && r.records.is_empty() {
        r.error = fatal.map(str::to_string);
    }
    // Keep the order of DNS_TYPES, then anything else, stable within a type.
    let rank = |t: &str| DNS_TYPES.iter().position(|x| *x == t).unwrap_or(DNS_TYPES.len());
    r.records.sort_by_key(|rec| rank(&rec.rtype));
    r
}

/// Compact type cell: `MX 10`, otherwise the type.
pub fn type_cell(rec: &DnsRecord) -> String {
    if rec.rtype == "MX" {
        if let Some(pref) = rec.data.split_whitespace().next() {
            return format!("MX {pref}");
        }
    }
    rec.rtype.clone()
}

/// Value cell: MX without its preference, names without the root dot.
pub fn value_cell(rec: &DnsRecord) -> String {
    let v = if rec.rtype == "MX" {
        rec.data.split_once(char::is_whitespace).map(|(_, h)| h.trim()).unwrap_or(&rec.data)
    } else {
        rec.data.as_str()
    };
    match rec.rtype.as_str() {
        "CNAME" | "NS" | "MX" | "PTR" => v.trim_end_matches('.').to_string(),
        _ => v.to_string(),
    }
}

/// One mtr hop, accumulated from `--raw` lines.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Hop {
    /// 0-based TTL index as mtr prints it (`#` shows index + 1).
    pub idx: u32,
    pub ip: Option<String>,
    pub name: Option<String>,
    pub sent: u32,
    pub recv: u32,
    pub last_us: u64,
    pub best_us: u64,
    pub worst_us: u64,
    pub sum_us: u64,
}

impl Hop {
    pub fn loss_pct(&self) -> f32 {
        if self.sent == 0 {
            0.0
        } else {
            100.0 * (self.sent.saturating_sub(self.recv)) as f32 / self.sent as f32
        }
    }

    pub fn avg_ms(&self) -> Option<f32> {
        (self.recv > 0).then_some(self.sum_us as f32 / self.recv as f32 / 1000.0)
    }

    pub fn worst_ms(&self) -> Option<f32> {
        (self.recv > 0).then_some(self.worst_us as f32 / 1000.0)
    }

    /// Hostname when mtr resolved one, else the IP, else `???`.
    pub fn host(&self) -> &str {
        self.name.as_deref().or(self.ip.as_deref()).unwrap_or("???")
    }
}

/// Live state of an `mtr --raw` stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MtrTrace {
    hops: BTreeMap<u32, Hop>,
    /// Probes sent so far (`x` lines) / per hop maximum, for a cycle readout.
    pub probes: u32,
}

impl MtrTrace {
    fn hop(&mut self, idx: u32) -> &mut Hop {
        self.hops.entry(idx).or_insert_with(|| Hop { idx, ..Default::default() })
    }

    /// Feed one raw line: `x idx seq`, `h idx ip`, `d idx name`, `p idx usec seq`.
    pub fn feed(&mut self, line: &str) {
        let mut it = line.split_whitespace();
        // A hop is a TTL, so it fits in a byte.
        let (Some(kind), Some(idx)) = (it.next(), it.next().and_then(|v| v.parse::<u8>().ok())) else {
            return;
        };
        let idx = u32::from(idx);
        match kind {
            "x" => {
                self.probes += 1;
                self.hop(idx).sent += 1;
            }
            "h" => {
                if let Some(ip) = it.next() {
                    self.hop(idx).ip = Some(ip.to_string());
                }
            }
            "d" => {
                if let Some(name) = it.next() {
                    let h = self.hop(idx);
                    if h.ip.as_deref() != Some(name) {
                        h.name = Some(name.to_string());
                    }
                }
            }
            "p" => {
                if let Some(us) = it.next().and_then(|v| v.parse::<u64>().ok()) {
                    let h = self.hop(idx);
                    h.recv += 1;
                    h.last_us = us;
                    h.sum_us = h.sum_us.saturating_add(us);
                    h.worst_us = h.worst_us.max(us);
                    h.best_us = if h.recv == 1 { us } else { h.best_us.min(us) };
                }
            }
            _ => {}
        }
    }

    /// Hops in order, cut after the first hop that is the destination (mtr
    /// keeps probing TTLs past it, which all answer from the same address).
    pub fn hops(&self) -> Vec<Hop> {
        let dest = self.hops.values().rev().find_map(|h| h.ip.clone());
        let mut out = Vec::new();
        for h in self.hops.values() {
            out.push(h.clone());
            if dest.is_some() && h.ip == dest {
                break;
            }
        }
        out
    }

    /// Completed cycles: the minimum probes any shown hop has received a send for.
    pub fn cycles(&self) -> u32 {
        self.hops().iter().map(|h| h.sent).min().unwrap_or(0)
    }
}

/// One response in a `curl -sSIL` redirect chain.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HttpResponse {
    pub proto: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Parse `curl -sSIL` output into the response chain.
pub fn parse_curl_head(text: &str) -> Vec<HttpResponse> {
    let mut out: Vec<HttpResponse> = Vec::new();
    for line in text.lines() {
        let l = line.trim_end_matches('\r');
        if l.starts_with("HTTP/") {
            let mut it = l.split_whitespace();
            let proto = it.next().unwrap_or("").to_string();
            let status = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            out.push(HttpResponse { proto, status, headers: Vec::new() });
        } else if let (Some(cur), Some((k, v))) = (out.last_mut(), l.split_once(':')) {
            if !k.is_empty() && !k.contains(' ') {
                cur.headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }
    out
}

/// `301 → 200`.
pub fn status_chain(chain: &[HttpResponse]) -> String {
    chain.iter().map(|r| r.status.to_string()).collect::<Vec<_>>().join(" → ")
}

/// TLS session + leaf certificate facts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TlsInfo {
    pub protocol: Option<String>,
    pub cipher: Option<String>,
    pub group: Option<String>,
    pub verification: Option<String>,
    pub subject: Option<String>,
    pub issuer: Option<String>,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub sans: Vec<String>,
}

/// Merge `openssl s_client -brief` output.
pub fn parse_openssl_brief(text: &str, t: &mut TlsInfo) {
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim().to_string();
        match k.trim() {
            "Protocol version" => t.protocol = Some(v),
            "Ciphersuite" => t.cipher = Some(v),
            "Negotiated TLS1.3 group" | "Server Temp Key" => t.group = Some(v),
            "Verification" => t.verification = Some(v),
            "Verification error" => t.verification = Some(format!("error: {v}")),
            "Peer certificate" if t.subject.is_none() => t.subject = Some(v),
            _ => {}
        }
    }
}

/// Merge `openssl x509 -noout -subject -issuer -dates -ext subjectAltName` output.
pub fn parse_x509(text: &str, t: &mut TlsInfo) {
    let mut in_san = false;
    for line in text.lines() {
        if in_san && line.starts_with(char::is_whitespace) {
            t.sans.extend(
                line.split(',').filter_map(|e| e.trim().strip_prefix("DNS:").or_else(|| e.trim().strip_prefix("IP Address:"))).map(str::to_string),
            );
            continue;
        }
        in_san = false;
        if line.contains("Subject Alternative Name") {
            in_san = true;
        } else if let Some(v) = line.strip_prefix("subject=") {
            t.subject = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("issuer=") {
            t.issuer = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("notBefore=") {
            t.not_before = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("notAfter=") {
            t.not_after = Some(v.trim().to_string());
        }
    }
}

/// `CN=kali.org` out of an RFC 2253-ish subject; else the whole string.
pub fn common_name(dn: &str) -> &str {
    dn.split(',').map(str::trim).find_map(|p| p.strip_prefix("CN=").or_else(|| p.strip_prefix("CN = "))).unwrap_or(dn)
}

/// Unix time of an openssl date (`Feb  7 17:42:25 2027 GMT`).
pub fn parse_openssl_date(s: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut it = s.split_whitespace();
    let m = it.next()?;
    let mon = MONTHS.iter().position(|x| *x == m)? as u32 + 1;
    let day: u32 = it.next()?.parse().ok()?;
    let mut hms = it.next()?.split(':').map(|v| v.parse::<u64>().ok());
    let (h, mi, se) = (hms.next()??, hms.next()??, hms.next()??);
    let year: i64 = it.next()?.parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=31).contains(&day) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    Some(days_from_civil(year, mon, day) * 86_400 + h * 3600 + mi * 60 + se)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm), for dates >= 1970.
fn days_from_civil(y: i64, m: u32, d: u32) -> u64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe as i64 - 719_468) as u64
}

/// Whole days from `now` until `not_after` (negative once expired).
pub fn days_left(not_after: &str, now_unix: u64) -> Option<i64> {
    let t = parse_openssl_date(not_after)? as i64;
    Some((t - now_unix as i64).div_euclid(86_400))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    fn fx(name: &str) -> String {
        read_fixture(&format!("lookglass/{name}")).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    #[test]
    fn dig_multi_query() {
        let r = parse_dig(&fx("dig_kali.org.txt"));
        assert_eq!(r.statuses.len(), 7);
        assert_eq!(r.status(), "NOERROR");
        assert_eq!(r.server.as_deref(), Some("1.1.1.1"));
        assert_eq!(r.query_ms.len(), 7);
        let types: Vec<&str> = r.records.iter().map(|x| x.rtype.as_str()).collect();
        assert_eq!(types.iter().filter(|t| **t == "MX").count(), 5);
        assert_eq!(types.first(), Some(&"A"));
        assert_eq!(types.last(), Some(&"SOA"));
        assert!(r.records.iter().all(|x| x.name == "kali.org"));
        let txt = r.records.iter().find(|x| x.data.starts_with("\"v=spf1")).unwrap();
        assert!(txt.data.contains("include:_spf.google.com include:sendgrid.net"));
    }

    #[test]
    fn dig_single_and_statuses() {
        let a = parse_dig(&fx("dig_kali.org_A.txt"));
        assert_eq!(a.records.len(), 2);
        assert_eq!(a.records[0].ttl, 253);
        assert_eq!(a.latency_ms(), Some(236));
        assert_eq!(a.status(), "");
        let nx = parse_dig(&fx("dig_cz-deck.invalid.txt"));
        assert_eq!(nx.status(), "NXDOMAIN");
        assert_eq!(nx.error, None, "a retried timeout is not a failure");
        assert!(nx.records.is_empty());
        let nodata = parse_dig(&fx("dig_doesnotexist.kali.org_A_nodata.txt"));
        assert_eq!(nodata.status(), "NOERROR");
        assert!(nodata.records.is_empty());
        let cname = parse_dig(&fx("dig_www.github.com_CNAME.txt"));
        assert_eq!(value_cell(&cname.records[0]), "github.com");
        let t = parse_dig(";; connection timed out; no servers could be reached\n");
        assert!(t.error.is_some());
    }

    #[test]
    fn mx_cells() {
        let r = parse_dig(&fx("dig_kali.org_MX.txt"));
        assert_eq!(type_cell(&r.records[0]), "MX 10");
        assert_eq!(value_cell(&r.records[0]), "alt1.aspmx.l.google.com");
    }

    #[test]
    fn mtr_raw_stream() {
        let mut t = MtrTrace::default();
        for l in fx("mtr_raw_kali.org.txt").lines() {
            t.feed(l);
        }
        let hops = t.hops();
        assert_eq!(hops[0].idx, 0);
        assert_eq!(hops[0].name.as_deref(), Some("_gateway"));
        assert_eq!(hops.last().unwrap().ip.as_deref(), Some("104.18.5.159"));
        // Cut at the first destination hop (index 8), not the TTL overshoot.
        assert_eq!(hops.len(), 9);
        let h1 = &hops[1];
        assert_eq!(h1.ip.as_deref(), Some("198.51.100.18"));
        assert!(h1.avg_ms().unwrap() > 200.0);
        assert!(h1.worst_ms().unwrap() >= h1.avg_ms().unwrap());
        assert!(hops.iter().all(|h| (0.0..=100.0).contains(&h.loss_pct())));
        assert!(t.cycles() >= 1);
    }

    #[test]
    fn mtr_extreme_numbers() {
        let mut t = MtrTrace::default();
        for l in ["p 0 18446744073709551615", "p 0 2", "h 4294967295 192.0.2.1", "h 256 192.0.2.1"] {
            t.feed(l);
        }
        let hops = t.hops();
        assert_eq!((hops.len(), hops[0].recv, hops[0].worst_us), (1, 2, u64::MAX));
    }

    #[test]
    fn curl_chain() {
        let c = parse_curl_head(&fx("curl_head_kali.org.txt"));
        assert_eq!(status_chain(&c), "301 → 200");
        assert_eq!(c[0].header("location"), Some("https://www.kali.org/"));
        assert_eq!(c[1].header("Server"), Some("cloudflare"));
        assert_eq!(c[1].header("strict-transport-security"), Some("max-age=2592000"));
    }

    #[test]
    fn tls_facts_and_expiry() {
        let mut t = TlsInfo::default();
        parse_openssl_brief(&fx("openssl_kali.org.txt"), &mut t);
        parse_x509(&fx("openssl_x509_kali.org.txt"), &mut t);
        assert_eq!(t.protocol.as_deref(), Some("TLSv1.3"));
        assert_eq!(t.cipher.as_deref(), Some("TLS_AES_256_GCM_SHA384"));
        assert_eq!(t.verification.as_deref(), Some("OK"));
        assert_eq!(t.sans, vec!["kali.org", "*.kali.org"]);
        assert_eq!(common_name(t.issuer.as_deref().unwrap()), "WE1");
        // 2026-12-04T00:00:00Z -> 2027-02-07T17:42:25Z
        let now = parse_openssl_date("Dec  4 00:00:00 2026 GMT").unwrap();
        assert_eq!(now, 1_796_342_400);
        assert_eq!(days_left(t.not_after.as_deref().unwrap(), now), Some(65));
        assert_eq!(parse_openssl_date("Jan  1 00:00:00 1970 GMT"), Some(0));
        assert_eq!(parse_openssl_date("Dec 31 23:59:59 9999 GMT"), Some(253_402_300_799));
        for bad in [
            "Feb 7 7:446744073709551615:5 2027",
            "Feb 1 9:9:9 92372036854775807",
            "Jan 1 0:0:0 -9223372036854775808",
            "Jan 0 0:0:0 2027",
            "Jan 1 24:0:0 2027",
        ] {
            assert_eq!(parse_openssl_date(bad), None, "{bad}");
        }
    }
}
