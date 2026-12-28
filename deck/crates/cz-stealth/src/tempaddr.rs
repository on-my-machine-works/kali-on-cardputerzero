//! The `use_tempaddr` values that the device has without Stealth, from the settings files that
//! `systemd-sysctl` reads.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use cz_os::files::{names_in, text};

const FOLDERS: [&str; 5] = [
    "etc/sysctl.d",
    "run/sysctl.d",
    "usr/local/lib/sysctl.d",
    "usr/lib/sysctl.d",
    "lib/sysctl.d",
];

/// The values for `all` and `default`.
pub fn configured(root: &Path) -> [String; 2] {
    // The first folder with a name wins, and a link to /dev/null hides that name.
    let mut files: BTreeMap<String, Option<PathBuf>> = BTreeMap::new();
    let mut add = |name: String, path: PathBuf| {
        if files.contains_key(&name) {
            return;
        }
        let target = fs::read_link(&path).unwrap_or_default();
        let inside = target
            .strip_prefix("/etc")
            .map(|rest| root.join("etc").join(rest));
        if target == Path::new("/dev/null") {
            files.insert(name, None);
        } else if let Some(path) = inside.ok().into_iter().chain([path]).find(|p| p.is_file()) {
            files.insert(name, Some(path));
        }
    };
    for path in FOLDERS
        .iter()
        .flat_map(|folder| names_in(&root.join(folder)))
    {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".conf") && !name.starts_with('.') {
            add(name, path);
        }
    }
    add("99-sysctl.conf".into(), root.join("etc/sysctl.conf"));
    let all: String = files
        .into_values()
        .flatten()
        .map(|path| text(path) + "\n")
        .collect();
    from_text(&all)
}

fn from_text(text: &str) -> [String; 2] {
    let mut any = None;
    let mut found = [None, None];
    let mut is_left_out = [false; 2];
    for line in text.lines().map(str::trim) {
        if line.starts_with(['#', ';']) {
            continue;
        }
        let (name, value) = match line.split_once('=') {
            Some((name, value)) => (name.trim(), Some(value.trim())),
            // `-net.ipv6.conf.all.use_tempaddr` leaves this name out of a pattern.
            None if line.starts_with('-') => (line, None),
            None => continue,
        };
        let name = name
            .strip_prefix('-')
            .unwrap_or(name)
            .trim()
            .replace('/', ".");
        let Some(place) = name.strip_prefix("net.ipv6.conf.") else {
            continue;
        };
        let place = place.strip_suffix(".use_tempaddr").unwrap_or_default();
        let which = ["all", "default"].iter().position(|name| *name == place);
        match (value, which) {
            (None, Some(i)) => is_left_out[i] = true,
            (Some(value), _) if value.parse::<i64>().is_err() => {}
            (value, Some(i)) => found[i] = value,
            (value, None) if place == "*" => any = value,
            _ => {}
        }
    }
    [0, 1].map(|i| {
        let from_pattern = any.filter(|_| !is_left_out[i]);
        found[i].or(from_pattern).unwrap_or("0").to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::from_text;

    #[test]
    fn the_last_value_wins_and_a_pattern_comes_after_a_name() {
        for (text, want) in [
            ("", ["0", "0"]),
            (
                "net.ipv6.conf.all.use_tempaddr=1\nnet.ipv6.conf.all.use_tempaddr = 2",
                ["2", "0"],
            ),
            ("net/ipv6/conf/default/use_tempaddr = -1", ["0", "-1"]),
            (
                "# net.ipv6.conf.all.use_tempaddr=2\n;net.ipv6.conf.all.use_tempaddr=2",
                ["0", "0"],
            ),
            ("net.ipv6.conf.all.use_tempaddr=x", ["0", "0"]),
            (
                "net.ipv6.conf.default.use_tempaddr=1\nnet.ipv6.conf.*.use_tempaddr=2",
                ["2", "1"],
            ),
            (
                "- net.ipv6.conf.*.use_tempaddr=2\n-net.ipv6.conf.all.use_tempaddr",
                ["0", "2"],
            ),
            (
                "net.ipv6.conf.wlan0.use_tempaddr=2\nnet.ipv4.ip_forward=1",
                ["0", "0"],
            ),
        ] {
            assert_eq!(from_text(text), want, "{text:?}");
        }
    }
}
