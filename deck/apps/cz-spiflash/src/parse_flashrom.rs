//! Pure parsers for `flashrom` probe and read output (strictly read-only).

use serde::Serialize;

/// Parsed flash chip metadata from `flashrom` output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChipInfo {
    pub vendor: String,
    pub name: String,
    pub size_kb: u64,
    pub bus: String,
    pub programmer: String,
    pub flashrom_version: String,
}

impl ChipInfo {
    /// Human-readable chip display name, e.g. `Winbond W25Q128.V`.
    pub fn display_name(&self) -> String {
        if self.vendor.is_empty() {
            self.name.clone()
        } else {
            format!("{} {}", self.vendor, self.name)
        }
    }

    /// Filesystem-safe chip slug for capture directories, e.g. `W25Q128.V`.
    pub fn slug(&self) -> String {
        let s: String = self
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if s.is_empty() {
            "unknown".into()
        } else {
            s
        }
    }

    /// Expected size in bytes.
    pub fn size_bytes(&self) -> u64 {
        self.size_kb.saturating_mul(1024)
    }
}

/// Outcome of `flashrom -p <programmer>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeResult {
    Found(ChipInfo),
    NotFound(String),
    Error(String),
}

/// Outcome of `flashrom -p <programmer> -r <path>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOutput {
    pub chip: Option<ChipInfo>,
    pub done: bool,
    pub error: Option<String>,
}

/// Parse `flashrom -p <programmer>` combined stdout/stderr.
pub fn parse_probe(output: &str) -> ProbeResult {
    let version = parse_version(output);
    let mut found: Option<ChipInfo> = None;
    let mut not_found = false;
    let mut err_lines: Vec<String> = Vec::new();

    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(chip) = parse_found_line(line, &version) {
            found = Some(chip);
        } else if line.contains("No EEPROM/flash device found") {
            not_found = true;
        } else if line.starts_with("Error:")
            || line.starts_with("Invalid ")
            || line.contains("initialization failed")
            || line.contains("not found")
            || line.contains("Permission denied")
        {
            err_lines.push(line.to_string());
        }
    }

    match found {
        // Something answered, such as the radio of a Cap, but flashrom does not know what.
        Some(chip) if chip.size_kb == 0 => {
            return ProbeResult::NotFound("Unknown chip: check the clip or Cap".into());
        }
        Some(chip) => return ProbeResult::Found(chip),
        None => {}
    }
    if not_found {
        return ProbeResult::NotFound("No flash chip found: check clip".into());
    }
    if !err_lines.is_empty() {
        return ProbeResult::Error(err_lines.join("; "));
    }
    ProbeResult::NotFound("No flash chip found: check clip".into())
}

/// Parse `flashrom -p <programmer> -r <file>` combined stdout/stderr.
pub fn parse_read(output: &str) -> ReadOutput {
    let version = parse_version(output);
    let mut chip = None;
    let mut done = false;
    let mut error = None;

    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(c) = parse_found_line(line, &version) {
            chip = Some(c);
        } else if line.contains("Reading flash... done.") {
            done = true;
        } else if line.contains("No EEPROM/flash device found") {
            error = Some("No flash chip found: check clip".into());
        } else if line.starts_with("Error:")
            || line.contains("FAILED")
            || line.contains("initialization failed")
            || line.contains("Permission denied")
        {
            error = Some(line.to_string());
        }
    }

    ReadOutput { chip, done, error }
}

fn parse_version(output: &str) -> String {
    for line in output.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("flashrom ") {
            if let Some(ver) = rest.split_whitespace().next() {
                return ver.to_string();
            }
        }
    }
    String::new()
}

/// Parse a line of the form:
/// `Found Winbond flash chip "W25Q128.V" (16384 kB, SPI) on dummy.`
fn parse_found_line(line: &str, version: &str) -> Option<ChipInfo> {
    let rest = line.strip_prefix("Found ")?;
    let (vendor_part, after_chip_kw) = rest.split_once(" flash chip \"")?;
    let (name, after_name) = after_chip_kw.split_once('"')?;
    let after_name = after_name.trim();

    let (size_kb, bus) = if let Some(paren_start) = after_name.find('(') {
        if let Some(paren_end) = after_name[paren_start + 1..].find(')') {
            let inside = &after_name[paren_start + 1..paren_start + 1 + paren_end];
            parse_size_and_bus(inside)
        } else {
            (0, String::new())
        }
    } else {
        (0, String::new())
    };

    let programmer = after_name
        .rsplit_once(" on ")
        .map(|(_, p)| p.trim().trim_end_matches('.').to_string())
        .unwrap_or_default();

    Some(ChipInfo {
        vendor: vendor_part.trim().to_string(),
        name: name.trim().to_string(),
        size_kb,
        bus,
        programmer,
        flashrom_version: version.to_string(),
    })
}

fn parse_size_and_bus(inside: &str) -> (u64, String) {
    let mut parts = inside.split(',');
    let size_part = parts.next().unwrap_or("").trim();
    let bus_part = parts.next().unwrap_or("").trim().to_string();

    let mut tokens = size_part.split_whitespace();
    let num: u64 = tokens.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let unit = tokens.next().unwrap_or("kB");
    let size_kb = match unit {
        "kB" | "KB" | "KiB" => num,
        "MB" | "MiB" => num.saturating_mul(1024),
        "B" => num / 1024,
        _ => num,
    };

    (size_kb, bus_part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    #[test]
    fn parses_probe_found_fixture() {
        let text = read_fixture("spiflash/flashrom_probe.txt").expect("fixture");
        let res = parse_probe(&text);
        assert_eq!(
            res,
            ProbeResult::Found(ChipInfo {
                vendor: "Winbond".into(),
                name: "W25Q128.V".into(),
                size_kb: 16384,
                bus: "SPI".into(),
                programmer: "dummy".into(),
                flashrom_version: "v1.6.0".into(),
            })
        );
        if let ProbeResult::Found(c) = res {
            assert_eq!(c.display_name(), "Winbond W25Q128.V");
            assert_eq!(c.size_bytes(), 16 * 1024 * 1024);
            assert_eq!(c.slug(), "W25Q128.V");
        }
    }

    #[test]
    fn parses_probe_none_fixture() {
        let text = read_fixture("spiflash/flashrom_probe_none.txt").expect("fixture");
        let res = parse_probe(&text);
        assert_eq!(
            res,
            ProbeResult::NotFound("No flash chip found: check clip".into())
        );
    }

    /// Recorded with a Cap LoRa-1262 on the header.
    #[test]
    fn a_radio_is_not_a_flash_chip() {
        let text = read_fixture("spiflash/flashrom_probe_unknown.txt").expect("fixture");
        assert!(text.contains("unknown SPI chip"));
        assert_eq!(
            parse_probe(&text),
            ProbeResult::NotFound("Unknown chip: check the clip or Cap".into())
        );
    }

    #[test]
    fn parses_probe_badchip_fixture() {
        let text = read_fixture("spiflash/flashrom_probe_badchip.txt").expect("fixture");
        let res = parse_probe(&text);
        match res {
            ProbeResult::Error(msg) => {
                assert!(msg.contains("Invalid chip"), "got: {msg}");
                assert!(msg.contains("initialization failed"), "got: {msg}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[test]
    fn parses_read_fixture() {
        let text = read_fixture("spiflash/flashrom_read.txt").expect("fixture");
        let out = parse_read(&text);
        assert!(out.done);
        assert!(out.error.is_none());
        let chip = out.chip.expect("chip info");
        assert_eq!(chip.vendor, "Winbond");
        assert_eq!(chip.name, "W25Q128.V");
        assert_eq!(chip.size_kb, 16384);
        assert_eq!(chip.bus, "SPI");
    }
}
