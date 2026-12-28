//! `KEY=VALUE` settings files. `scripts/tests/data/conf-values.tsv` has the rules.

use std::fs::{self, Permissions};
use std::io::{ErrorKind, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::files::{make_dir, replace, rewrite};

/// The key and the rest after `=`. `None` for notes and other lines.
fn split(line: &str) -> Option<(&str, &str)> {
    let mut line = line.trim_start();
    if let Some(rest) = line.strip_prefix("export") {
        if rest.starts_with(char::is_whitespace) {
            line = rest.trim_start();
        }
    }
    let (key, value) = line.split_once('=')?;
    (!key.starts_with('#')).then(|| (key.trim_end(), value.trim()))
}

pub fn get<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().rev().find_map(|line| {
        let (_, v) = split(line).filter(|(name, _)| *name == key)?;
        if let Some(quote) = v.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            return v[1..].split(quote).next();
        }
        let note = v
            .char_indices()
            .find(|&(i, c)| c == '#' && (i == 0 || v[..i].ends_with(char::is_whitespace)));
        Some(note.map_or(v, |(i, _)| v[..i].trim_end()))
    })
}

/// The settings with new values. The first line of a key takes the new value, more lines of that
/// key go away, and a new key comes last. All other lines stay as they are.
pub fn set(text: &[u8], pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 64);
    let mut missing: Vec<_> = pairs.iter().collect();
    for line in text.split_inclusive(|b| *b == b'\n') {
        let shown = String::from_utf8_lossy(line);
        let name = split(&shown).map(|(name, _)| name);
        if let Some(at) = missing.iter().position(|(key, _)| Some(*key) == name) {
            let (key, value) = missing.remove(at);
            let end = if line.ends_with(b"\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            out.extend_from_slice(format!("{key}={value}{end}").as_bytes());
        } else if !pairs.iter().any(|(key, _)| Some(*key) == name) {
            out.extend_from_slice(line);
        }
    }
    if out.last().is_some_and(|b| *b != b'\n') {
        out.push(b'\n');
    }
    for (key, value) in missing {
        out.extend_from_slice(format!("{key}={value}\n").as_bytes());
    }
    out
}

/// Saves settings, and keeps the notes and the other settings of the user. A new file starts
/// with `header`. Without a `mode`, the file keeps its own.
pub fn save(path: &Path, header: &str, pairs: &[(&str, &str)], mode: Option<u32>) -> Result<()> {
    if let Some(folder) = path.parent().filter(|folder| !folder.is_dir()) {
        make_dir(folder, 0o755)?;
    }
    let old = match fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => format!("{header}\n").into_bytes(),
        old => old?,
    };
    let new = set(&old, pairs);
    match mode {
        Some(mode) => replace(path, &new, |file| {
            file.set_permissions(Permissions::from_mode(mode))
        }),
        None => rewrite(path, &new, 0o644),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_like_the_shell_scripts() {
        let cases = include_str!("../../../../scripts/tests/data/conf-values.tsv");
        let mut n = 0;
        for case in cases.lines().skip_while(|l| l.starts_with("# ")) {
            let (text, want) = case.rsplit_once('\t').expect("two columns");
            let text = text.replace("\\r", "\r").replace("\\n", "\n");
            let want = (want != "-").then_some(want);
            assert_eq!(get(&text, "KEY"), want, "{text:?}");
            n += 1;
        }
        assert!(n > 20, "{n} cases");
    }

    #[test]
    fn a_new_value_keeps_everything_else() {
        let set = |text: &str| {
            let new = set(text.as_bytes(), &[("A", "1"), ("B", "x y")]);
            String::from_utf8(new).unwrap()
        };
        for (old, new) in [
            ("", "A=1\nB=x y\n"),
            ("# note", "# note\nA=1\nB=x y\n"),
            ("# A=0\n\nB=0\nC=\"3\"\n", "# A=0\n\nB=x y\nC=\"3\"\nA=1\n"),
            (
                " export A = 0 # old\nA=2\n\tB=0\nAB=0\n",
                "A=1\nB=x y\nAB=0\n",
            ),
            ("A=0\r\nC=0\r\nB=0", "A=1\r\nC=0\r\nB=x y\n"),
            (
                "exportA=0\nno line\nA B=0\n",
                "exportA=0\nno line\nA B=0\nA=1\nB=x y\n",
            ),
        ] {
            assert_eq!(set(old), new, "{old:?}");
            assert_eq!(set(new), new, "{old:?} again");
            assert_eq!(get(new, "B"), Some("x y"), "{old:?}");
        }
        assert_eq!(
            super::set(b"\xff=\xfe\nA=0\n", &[("A", "1")]),
            b"\xff=\xfe\nA=1\n"
        );
    }

    #[test]
    fn a_saved_file_keeps_its_mode_or_gets_one() {
        let folder = std::env::temp_dir().join(format!("cz-os-conf-{}", std::process::id()));
        let path = folder.join("default/tool");
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        save(&path, "# Header", &[("A", "1")], None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"# Header\nA=1\n");
        assert_eq!(mode(), 0o644);
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        save(&path, "# Header", &[("A", "2")], None).unwrap();
        assert_eq!(
            (fs::read(&path).unwrap(), mode()),
            (b"# Header\nA=2\n".into(), 0o640)
        );
        save(&path, "", &[("B", "3")], Some(0o600)).unwrap();
        assert_eq!(
            (fs::read(&path).unwrap(), mode()),
            (b"# Header\nA=2\nB=3\n".into(), 0o600)
        );
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(folder).unwrap();
    }
}
