//! Text rules of the Python version, which wrote the profiles and states that are on devices now.

use std::fmt::Write as _;

pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `str.splitlines`: more line ends than `str::lines` has.
pub fn lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = |c: char| {
            matches!(
                c,
                '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'
                    ..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
            )
        };
        let Some(at) = rest.find(end) else {
            out.push(rest);
            break;
        };
        out.push(&rest[..at]);
        let tail = &rest[at..];
        let width = if tail.starts_with("\r\n") {
            2
        } else {
            tail.chars().next().map_or(0, char::len_utf8)
        };
        rest = &tail[width..];
    }
    out
}

pub fn uncommented(line: &str) -> &str {
    strip(line.split('#').next().unwrap_or_default())
}

/// Text in quotes for an error, with control characters escaped.
pub fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => out.extend(['\\', c]),
            c if c.is_control() || (c != ' ' && is_space(c)) => {
                let code = u32::from(c);
                let _ = if code < 0x100 {
                    write!(out, "\\x{code:02x}")
                } else {
                    write!(out, "\\u{code:04x}")
                };
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

pub fn quoted_list<S: AsRef<str>>(items: &[S]) -> String {
    let items: Vec<_> = items.iter().map(|i| quoted(i.as_ref())).collect();
    format!("[{}]", items.join(", "))
}

pub fn shell_word(text: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(safe) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', r#"'"'"'"#))
}

pub fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// A decimal number in a range. Signs and spaces are not accepted.
pub fn number(text: &str, range: std::ops::RangeInclusive<u32>) -> Option<u32> {
    let n = is_digits(text).then(|| text.parse().ok()).flatten()?;
    range.contains(&n).then_some(n)
}

/// A name that starts with a letter, a digit or `_`, as profile names and SSH users do.
pub fn is_name(text: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.len() <= 64
        && text.starts_with(word)
        && text.chars().all(|c| word(c) || c == '.' || c == '-')
}

pub fn is_host_name(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|label| {
            let edge = |c: char| c.is_ascii_alphanumeric();
            label.len() <= 63
                && label.starts_with(edge)
                && label.ends_with(edge)
                && label.chars().all(|c| edge(c) || c == '-')
        })
}

/// Replaces each run of other characters with one `-`, for a name made from a title or a file name.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || "_.-".contains(c) {
            if std::mem::take(&mut gap) {
                out.push('-');
            }
            out.push(c);
        } else {
            gap = true;
        }
    }
    out.trim_matches(['-', '.']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_spaces_follow_python() {
        assert_eq!(
            lines("a\r\nb\rc\n\nd\x0be\u{2028}f\u{85}g\n"),
            ["a", "b", "c", "", "d", "e", "f", "g"]
        );
        assert!(lines("").is_empty());
        assert_eq!(strip("\x1f\u{3000} a b \x1c\n"), "a b");
        assert_eq!(uncommented("  key = 1 # why # more"), "key = 1");
    }

    #[test]
    fn quotes_follow_python() {
        for (text, want) in [
            ("plain é中", "'plain é中'"),
            ("it's", r#""it's""#),
            (r#"a'b"c\"#, r#"'a\'b"c\\'"#),
            (
                "a\tb\nc\r\0\x7f\u{a0}\u{2028}",
                r"'a\tb\nc\r\x00\x7f\xa0\u2028'",
            ),
        ] {
            assert_eq!(quoted(text), want);
        }
        assert_eq!(quoted_list(&["a", "b'"]), r#"['a', "b'"]"#);
    }

    #[test]
    fn a_shell_word_stays_one_word() {
        assert_eq!(shell_word("/a-b_c.d:1,2=3@4%5+6"), "/a-b_c.d:1,2=3@4%5+6");
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("a b;$(c)'d"), r#"'a b;$(c)'"'"'d'"#);
        assert_eq!(shell_word("é"), "'é'");
    }

    #[test]
    fn names_and_numbers() {
        assert!(is_name("a") && is_name("_x.y-z") && is_name(&"a".repeat(64)));
        assert!(
            !is_name("") && !is_name("-a") && !is_name(".a") && !is_name("a b") && !is_name("a/b")
        );
        assert!(!is_name("é") && !is_name(&"a".repeat(65)) && !is_name("a\n"));
        assert!(is_host_name("a.b-c.example") && is_host_name("10.0.0.1"));
        for bad in [
            "",
            ".",
            "a.",
            "a..b",
            "-a",
            "a-",
            "a_b",
            "é",
            &"a".repeat(64),
        ] {
            assert!(!is_host_name(bad), "{bad}");
        }
        assert_eq!(number("080", 1..=65535), Some(80));
        for bad in ["", "+80", "-1", " 1", "65536", "99999999999999", "٣"] {
            assert_eq!(number(bad, 0..=65535), None, "{bad}");
        }
        assert_eq!(slug("Kafé node!"), "Kaf-node");
        assert_eq!(slug("  -.a  b"), "a-b");
        assert_eq!(slug("%%%"), "");
    }
}
