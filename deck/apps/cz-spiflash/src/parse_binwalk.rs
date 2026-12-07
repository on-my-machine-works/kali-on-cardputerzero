//! Pure parser for `binwalk` firmware signature tables.

use serde::Serialize;

/// One signature/partition entry discovered by `binwalk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PartitionEntry {
    pub offset: u64,
    pub hex_offset: String,
    /// Estimated byte span until the next signature (or end of image).
    pub size_gap: u64,
    /// Short signature type (text before the first comma).
    pub kind: String,
    /// Full binwalk description line.
    pub description: String,
}

/// Parse `binwalk <file>` table output into ordered [`PartitionEntry`] records.
///
/// If `total_bytes` is `Some(n)`, the last entry's `size_gap` is `n.saturating_sub(offset)`.
pub fn parse_binwalk(output: &str, total_bytes: Option<u64>) -> Vec<PartitionEntry> {
    let mut entries = Vec::new();

    for raw in output.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with("DECIMAL")
            || line.starts_with("---")
        {
            continue;
        }
        if let Some(entry) = parse_table_line(line) {
            entries.push(entry);
        }
    }

    compute_gaps(&mut entries, total_bytes);
    entries
}

fn parse_table_line(line: &str) -> Option<PartitionEntry> {
    let (dec_tok, rest) = split_first_token(line)?;
    let offset: u64 = dec_tok.parse().ok()?;
    let (hex_tok, desc) = split_first_token(rest)?;
    if !hex_tok.starts_with("0x") && !hex_tok.starts_with("0X") {
        return None;
    }
    let description = desc.trim().to_string();
    if description.is_empty() {
        return None;
    }
    let kind = description
        .split(',')
        .next()
        .unwrap_or(&description)
        .trim()
        .to_string();

    Some(PartitionEntry {
        offset,
        hex_offset: hex_tok.to_string(),
        size_gap: 0,
        kind,
        description,
    })
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let end = s.find(char::is_whitespace)?;
    Some((&s[..end], s[end..].trim_start()))
}

fn compute_gaps(entries: &mut [PartitionEntry], total_bytes: Option<u64>) {
    for i in 0..entries.len() {
        let cur = entries[i].offset;
        if let Some(next) = entries.get(i + 1) {
            entries[i].size_gap = next.offset.saturating_sub(cur);
        } else if let Some(total) = total_bytes {
            entries[i].size_gap = total.saturating_sub(cur);
        } else {
            entries[i].size_gap = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    #[test]
    fn parses_binwalk_fixture() {
        let text = read_fixture("spiflash/binwalk.txt").expect("fixture");
        let entries = parse_binwalk(&text, Some(393_216));
        assert_eq!(entries.len(), 4);

        assert_eq!(entries[0].offset, 0);
        assert_eq!(entries[0].hex_offset, "0x0");
        assert_eq!(entries[0].size_gap, 64);
        assert_eq!(entries[0].kind, "uImage header");
        assert!(entries[0].description.contains("CZ Linux-6.6.0"));

        assert_eq!(entries[1].offset, 64);
        assert_eq!(entries[1].hex_offset, "0x40");
        assert_eq!(entries[1].size_gap, 65_536 - 64);
        assert_eq!(entries[1].kind, "gzip compressed data");

        assert_eq!(entries[2].offset, 65_536);
        assert_eq!(entries[2].hex_offset, "0x10000");
        assert_eq!(entries[2].size_gap, 262_144 - 65_536);
        assert_eq!(entries[2].kind, "Squashfs filesystem");

        assert_eq!(entries[3].offset, 262_144);
        assert_eq!(entries[3].hex_offset, "0x40000");
        assert_eq!(entries[3].size_gap, 393_216 - 262_144);
        assert_eq!(entries[3].kind, "JFFS2 filesystem");
    }

    #[test]
    fn handles_empty_or_header_only() {
        let text = "DECIMAL       HEXADECIMAL     DESCRIPTION\n----------------------------------------\n";
        assert!(parse_binwalk(text, None).is_empty());
    }
}
