//! Release notes are Markdown for the GitHub release page. These are the few marks they use.

use serde_json::Value;

use crate::remote::Offer;

/// Printable ASCII without marks, because the fonts of the panel have nothing else.
pub fn for_panel(note: &str) -> String {
    let text = plain(note, false);
    let text: String = text.chars().filter(char::is_ascii).collect();
    text.trim().to_string()
}

/// With the address after the text of a link.
pub fn for_terminal(note: &str) -> String {
    plain(note, true).trim().to_string()
}

pub fn of(offer: &Offer) -> impl Iterator<Item = &str> {
    let notes = offer.manifest["notes"].as_array();
    notes.into_iter().flatten().filter_map(Value::as_str)
}

fn plain(note: &str, with_address: bool) -> String {
    let words: Vec<_> = note.split_whitespace().collect();
    let text = without_links(&words.join(" "), with_address);
    without_bold(&text).replace('`', "")
}

/// `[text](address)`
fn without_links(mut text: &str, with_address: bool) -> String {
    let mut out = String::new();
    while let Some(at) = text.find('[') {
        out += &text[..at];
        text = &text[at + 1..];
        let link = text.split_once(']').filter(|(name, _)| !name.is_empty());
        let link = link.and_then(|(name, rest)| {
            let (address, rest) = rest.strip_prefix('(')?.split_once(')')?;
            Some((name, address, rest))
        });
        let Some((name, address, rest)) = link else {
            out.push('[');
            continue;
        };
        out += name;
        if with_address {
            out += &format!(" ({address})");
        }
        text = rest;
    }
    out + text
}

/// `**text**` and `__text__`
fn without_bold(mut text: &str) -> String {
    let mut out = String::new();
    while let Some(first) = text.chars().next() {
        let mark = if first == '*' { "**" } else { "__" };
        let bold = text.strip_prefix(mark).and_then(|rest| {
            let second = rest.char_indices().nth(1)?.0;
            let end = second + rest[second..].find(mark)?;
            Some((&rest[..end], &rest[end + mark.len()..]))
        });
        match bold {
            Some((inside, rest)) => {
                out += inside;
                text = rest;
            }
            None => {
                out.push(first);
                text = &text[first.len_utf8()..];
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_loses_its_marks() {
        for (note, panel, terminal) in [
            ("plain", "plain", "plain"),
            ("  two \n words\t", "two words", "two words"),
            (
                "see [the docs](https://x/y) now",
                "see the docs now",
                "see the docs (https://x/y) now",
            ),
            (
                "**Bold**, __also__ and `code`",
                "Bold, also and code",
                "Bold, also and code",
            ),
            (
                "a [b] (c) [](d) [e](f",
                "a [b] (c) [](d) [e](f",
                "a [b] (c) [](d) [e](f",
            ),
            ("[a[b](c)", "a[b", "a[b (c)"),
            ("[**x**](u)**", "x**", "x (u)**"),
            ("**** **a*b** _c_ __", "** a*b** _c_ __", "** a*b** _c_ __"),
            ("Größe 5 µA ✨", "Gre 5 A", "Größe 5 µA ✨"),
        ] {
            assert_eq!(for_panel(note), panel, "{note:?}");
            assert_eq!(for_terminal(note), terminal, "{note:?}");
        }
    }
}
