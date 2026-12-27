//! Base64 for WireGuard keys (strict) and for shared proxy addresses (as loose as Python is).

fn value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn decode(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || text.len() - body.len() > 2 {
        return None;
    }
    let digits: Option<Vec<_>> = body.bytes().map(value).collect();
    digits.map(|d| join(&d))
}

/// Accepts the URL alphabet too, needs no `=` at the end, and skips other characters.
pub fn decode_loose(text: &str) -> Option<Vec<u8>> {
    let digit = |b| match b {
        b'-' => Some(62),
        b'_' => Some(63),
        b => value(b),
    };
    let digits: Vec<_> = text.split('=').next()?.bytes().filter_map(digit).collect();
    (text.is_ascii() && digits.len() % 4 != 1).then(|| join(&digits))
}

fn join(digits: &[u8]) -> Vec<u8> {
    let (mut out, mut bits, mut have) = (Vec::new(), 0u32, 0);
    for digit in digits {
        bits = bits << 6 | u32::from(*digit);
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict() {
        assert_eq!(decode("AAECAwQ=").unwrap(), [0, 1, 2, 3, 4]);
        assert_eq!(decode("/+8=").unwrap(), [255, 239]);
        assert_eq!(decode("").unwrap(), b"");
        for bad in [
            "AAECAwQ", "A===", "AA=A", "AA\nA", "_-8=", "AAAA====", "é===",
        ] {
            assert_eq!(decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn loose() {
        for text in ["YTpi", "YTpi=", "Y T\np!i"] {
            assert_eq!(decode_loose(text).unwrap(), b"a:b", "{text}");
        }
        assert_eq!(decode_loose("_-8").unwrap(), [255, 239]);
        assert_eq!(
            decode_loose("YWE=YTpi").unwrap(),
            b"aa",
            "nothing counts after the end"
        );
        assert_eq!(decode_loose("!!!").unwrap(), b"");
        assert_eq!(decode_loose("YTpiY"), None);
        assert_eq!(decode_loose("é"), None);
    }
}
