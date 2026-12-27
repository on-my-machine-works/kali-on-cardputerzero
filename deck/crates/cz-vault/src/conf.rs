//! `KEY=VALUE` settings files. `scripts/tests/data/conf-values.tsv` has the rules.

pub fn get<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().rev().find_map(|line| {
        let mut line = line.trim_start();
        if let Some(rest) = line.strip_prefix("export") {
            if rest.starts_with(char::is_whitespace) {
                line = rest.trim_start();
            }
        }
        let v = line
            .strip_prefix(key)?
            .trim_start()
            .strip_prefix('=')?
            .trim();
        if let Some(quote) = v.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            return v[1..].split(quote).next();
        }
        let note = v
            .char_indices()
            .find(|&(i, c)| c == '#' && (i == 0 || v[..i].ends_with(char::is_whitespace)));
        Some(note.map_or(v, |(i, _)| v[..i].trim_end()))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_like_the_shell_scripts() {
        let cases = include_str!("../../../../scripts/tests/data/conf-values.tsv");
        let mut n = 0;
        for case in cases.lines().skip_while(|l| l.starts_with("# ")) {
            let (text, want) = case.rsplit_once('\t').expect("two columns");
            let text = text.replace("\\r", "\r").replace("\\n", "\n");
            let want = (want != "-").then_some(want);
            assert_eq!(super::get(&text, "KEY"), want, "{text:?}");
            n += 1;
        }
        assert!(n > 20, "{n} cases");
    }
}
