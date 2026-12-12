//! The web search engine for Chawan (Web Browser > Search Engine).
//!
//! `cz-search`, Chawan's local CGI for the start page, the URL bar and the SEARCH
//! soft key, reads the choice from `$XDG_CONFIG_HOME/czctl/search_engine`. The
//! `custom` engine uses the address in `czctl/search_url`, with `%s` for the words;
//! it is in the cycle only while that file holds such an address.

use flipper_ui::xdg;

/// The saved value, then the name in the menu. `cz-search` knows the same values.
const ENGINES: [(&str, &str); 5] = [
    ("ddg", "DuckDuckGo"),
    ("bing", "Bing"),
    ("brave", "Brave"),
    ("marginalia", "Marginalia"),
    ("custom", "Custom"),
];

fn has_custom(url: Option<String>) -> bool {
    url.is_some_and(|u| u.contains("%s"))
}

/// The index in `ENGINES`: unknown values, and `custom` without an address, are DuckDuckGo.
fn index(saved: Option<String>, custom: bool) -> usize {
    let saved = saved.unwrap_or_default();
    match ENGINES.iter().position(|(key, _)| *key == saved.trim()) {
        Some(i) if ENGINES[i].0 != "custom" || custom => i,
        _ => 0,
    }
}

fn step_index(cur: usize, forward: bool, custom: bool) -> usize {
    let n = if custom { ENGINES.len() } else { ENGINES.len() - 1 };
    if forward {
        (cur + 1) % n
    } else {
        (cur + n - 1) % n
    }
}

fn current() -> (usize, bool) {
    let custom = has_custom(xdg::read_pref("search_url"));
    (index(xdg::read_pref("search_engine"), custom), custom)
}

pub fn status() -> String {
    format!("< {} >", ENGINES[current().0].1)
}

pub fn step(forward: bool) -> bool {
    let (cur, custom) = current();
    let next = ENGINES[step_index(cur, forward, custom)].0;
    xdg::write_pref("search_engine", &format!("{next}\n")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_missing_values_are_duckduckgo() {
        assert_eq!(index(None, false), 0);
        assert_eq!(index(Some("google\n".into()), true), 0);
        assert_eq!(index(Some("bing\n".into()), false), 1);
    }

    #[test]
    fn custom_needs_an_address_with_the_words() {
        assert!(!has_custom(Some("https://example.org/?q=".into())));
        assert!(has_custom(Some("https://example.org/?q=%s\n".into())));
        assert_eq!(index(Some("custom".into()), false), 0);
        assert_eq!(index(Some("custom".into()), true), 4);
    }

    #[test]
    fn the_cycle_wraps_and_skips_custom_without_an_address() {
        assert_eq!(step_index(3, true, false), 0);
        assert_eq!(step_index(0, false, false), 3);
        assert_eq!(step_index(3, true, true), 4);
        assert_eq!(step_index(0, false, true), 4);
    }
}
