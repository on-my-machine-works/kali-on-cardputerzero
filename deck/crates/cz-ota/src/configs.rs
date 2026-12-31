//! Config files that a user may have edited. An update never replaces an edit: it writes our new
//! default next to it, and a retired file with an edit keeps its content under another name.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use cz_os::{files, sha256::Sha256};

/// Settings that the tools write on the device.
pub const KEEP_IF_PRESENT: [&str; 5] = [
    "etc/default/cz-stealth",
    "etc/default/cz-hdmi-desktop",
    "etc/default/cz-cap-uart",
    "etc/default/cz-board",
    "etc/default/cz-ui-mode",
];
/// An older release has cz-vault and cz-tunnel as programs, not as links to cz-sys. The kernel can
/// start cz-vault at every moment, so cz-sys never goes away.
const NEVER_PRUNED: [&str; 2] = ["etc/cz-release", "usr/bin/cz-sys"];
pub const TRACKED: [&str; 12] = [
    "etc/bash.bashrc",
    "etc/bluetooth/main.conf",
    "etc/chromium.d/50-cz-lowram",
    "etc/chromium.d/zz-cz-lowram",
    "etc/default/earlyoom",
    "etc/default/gpsd",
    "etc/default/zramswap",
    "etc/gtk-3.0/settings.ini",
    "etc/initramfs-tools/modules",
    "etc/umtprd/umtprd.conf",
    "etc/xdg/mimeapps.list",
    "etc/zsh/zshrc",
];
/// An edited copy still counts from `/etc`, so it stays there.
const MOVED_FROM_ETC: [&str; 11] = [
    "etc/NetworkManager/conf.d/20-wifi-powersave.conf",
    "etc/NetworkManager/conf.d/25-cz-privacy.conf",
    "etc/sysctl.d/50-cz-network.conf",
    "etc/systemd/journald.conf.d/volatile.conf",
    "etc/modules-load.d/cardputerzero.conf",
    "etc/czctl/ov-config.yaml",
    "etc/czctl/tealdeer/config.toml",
    "etc/czctl/desktop/sway-config",
    "etc/czctl/desktop/foot.ini",
    "etc/czctl/desktop/fuzzel.ini",
    "etc/czctl/chawan/config.toml",
];
/// The scripts that build an update read the same file.
const KNOWN_DEFAULTS: &str = include_str!("../../../../scripts/lib/known-stock-conffiles.tsv");

fn is_known_default(rel: &str, hash: &str) -> bool {
    let mut rows = KNOWN_DEFAULTS.lines();
    rows.any(|row| row.split_once('\t') == Some((rel, hash)))
}

pub fn is_never_pruned(rel: &str) -> bool {
    NEVER_PRUNED.contains(&rel) || KEEP_IF_PRESENT.contains(&rel)
}

#[derive(Debug, PartialEq)]
pub struct Installed {
    /// The kind, the mode and the hash, as in `FILEHASH.txt`. Old records do not have them.
    pub entry: Option<String>,
    pub hash: Option<String>,
    pub size: u64,
    pub mtime: i64,
}

pub type Record = BTreeMap<String, Installed>;

/// `kind mode hash size mtime path`, or from an old release `path size mtime [hash]`.
pub fn parse_record(text: &str) -> Record {
    let mut record = Record::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let (entry, hash, size, mtime, rel) = match fields[..] {
            [kind @ ("f" | "l"), mode, hash, size, mtime, rel] => {
                let entry = format!("{kind}\t{mode}\t{hash}");
                (Some(entry), hash, size, mtime, rel)
            }
            [rel, size, mtime, hash] => (None, hash, size, mtime, rel),
            [rel, size, mtime] => (None, "", size, mtime, rel),
            _ => continue,
        };
        let (Ok(size), Ok(mtime)) = (size.parse(), mtime.parse()) else {
            continue;
        };
        let hash = Some(hash.trim()).filter(|hash| !hash.is_empty());
        let installed = Installed {
            entry,
            hash: hash.map(str::to_string),
            size,
            mtime,
        };
        record.insert(rel.trim().trim_start_matches('/').to_string(), installed);
    }
    record
}

pub fn mtime(meta: &fs::Metadata) -> i64 {
    meta.mtime() * 1_000_000_000 + meta.mtime_nsec()
}

pub fn hash_file(path: &Path) -> io::Result<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    hash_open_file(file)
}

pub fn hash_open_file(mut file: File) -> io::Result<String> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let mut hash = Sha256::default();
    let mut buf = vec![0; 128 << 10];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(hex(hash)),
            n => hash.update(&buf[..n]),
        }
    }
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    let mut hash = Sha256::default();
    hash.update(bytes);
    hex(hash)
}

/// The content of a file, or the target of a link.
pub fn hash(path: &Path) -> io::Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_symlink() {
        return hash_file(path);
    }
    Ok(hash_bytes(fs::read_link(path)?.as_os_str().as_bytes()))
}

fn hex(hash: Sha256) -> String {
    let mut text = String::with_capacity(64);
    for byte in hash.finalize() {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// A link counts, also when its target is a folder or gone.
pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_dir())
}

pub fn is_masked(rel: &str, path: &Path) -> bool {
    rel.starts_with("etc/systemd/")
        && fs::read_link(path).is_ok_and(|to| to == Path::new("/dev/null"))
}

/// The name for our new default or for a retired edit. Chromium reads every file in its folder
/// but `*.dpkg*`.
pub fn beside(rel: &str, suffix: &str) -> String {
    let hidden = if rel.starts_with("etc/chromium.d/") {
        ".dpkg"
    } else {
        ""
    };
    format!("{rel}{hidden}{suffix}")
}

/// Every place of a `.cz-new` file that can wait for the user.
pub fn waiting(root: &Path) -> Vec<String> {
    const OLD: [&str; 4] = [
        "etc/czctl/chawan/config.toml",
        "etc/czctl/desktop/foot.ini",
        "etc/czctl/desktop/fuzzel.ini",
        "etc/czctl/desktop/sway-config",
    ];
    let mut names: Vec<_> = TRACKED.into_iter().chain(OLD).collect();
    names.sort();
    let names = names.into_iter().map(|rel| beside(rel, ".cz-new"));
    let there = names.filter(|name| exists(&root.join(name)));
    there.map(|name| format!("/{name}")).collect()
}

/// Retired files that an update renamed to `.cz-save`, and that are still there.
pub fn saved(root: &Path, list: &Path) -> Vec<String> {
    let list = files::text(list);
    let mut names: Vec<_> = list.lines().collect();
    names.retain(|name| root.join(name.trim_start_matches('/')).is_file());
    names.sort();
    names.dedup();
    names.into_iter().map(str::to_string).collect()
}

fn is_edited(rel: &str, path: &Path, old: Option<&Installed>) -> io::Result<bool> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(false);
    };
    if !TRACKED.contains(&rel) || !meta.is_file() {
        return Ok(TRACKED.contains(&rel));
    }
    let now = hash_file(path)?;
    Ok(match old.and_then(|old| old.hash.as_ref()) {
        Some(before) => now != *before,
        None => !is_known_default(rel, &now),
    })
}

/// A rollback leaves it alone: an edit since the update is newer than the copy in the backup.
pub fn is_newer_than_backup(rel: &str, path: &Path, old: Option<&Installed>) -> io::Result<bool> {
    let is_kept = MOVED_FROM_ETC.contains(&rel) && fs::symlink_metadata(path).is_ok();
    Ok(is_kept || is_edited(rel, path, old)?)
}

#[derive(Debug, PartialEq)]
pub enum Retired {
    Keep,
    Remove,
    /// Renamed, so that a unit or a rule without its program is not used.
    Save,
}

/// What to do with a file that the new release does not have.
pub fn retire(rel: &str, path: &Path, old: Option<&Installed>) -> io::Result<Retired> {
    if !exists(path) {
        return Ok(Retired::Keep);
    }
    if !rel.starts_with("etc/") {
        return Ok(Retired::Remove);
    }
    if is_masked(rel, path) || is_edited(rel, path, old)? {
        return Ok(Retired::Keep);
    }
    if !fs::symlink_metadata(path)?.is_file() {
        return Ok(Retired::Remove);
    }
    let now = hash_file(path)?;
    let is_ours = is_known_default(rel, &now)
        || old.is_some_and(|old| old.hash.as_deref() == Some(now.as_str()));
    Ok(match is_ours {
        true => Retired::Remove,
        false if MOVED_FROM_ETC.contains(&rel) => Retired::Keep,
        false => Retired::Save,
    })
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Install,
    /// The file stays, and the new default goes next to it.
    Beside,
    Keep,
}

/// What to do with a tracked config file. `new` is the hash in the update.
pub fn decide(rel: &str, path: &Path, old: Option<&Installed>, new: &str) -> io::Result<Decision> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(Decision::Install);
    };
    let old = old.and_then(|old| old.hash.as_deref());
    let now = match meta.is_file() {
        true => hash_file(path)?,
        // The user made it a link, for example.
        false => String::new(),
    };
    let (is_ours, is_new_default) = match old {
        Some(old) => (now == old, new != old),
        None => (
            now == new || is_known_default(rel, &now),
            now != new && !is_known_default(rel, new),
        ),
    };
    Ok(match (is_ours, now != new && is_new_default) {
        (true, _) => Decision::Install,
        (false, true) => Decision::Beside,
        (false, false) => Decision::Keep,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    const GPSD: &str = "etc/default/gpsd";

    fn known(rel: &str) -> &'static str {
        let row = KNOWN_DEFAULTS.lines().find(|row| row.starts_with(rel));
        row.unwrap().split_once('\t').unwrap().1
    }

    #[test]
    fn the_table_has_a_path_and_a_hash_in_each_row() {
        let rows: Vec<_> = KNOWN_DEFAULTS
            .lines()
            .filter(|row| !row.starts_with('#'))
            .collect();
        assert!(rows.len() > 10);
        for row in rows {
            let (rel, hash) = row.split_once('\t').expect(row);
            assert!(TRACKED.contains(&rel), "{row}");
            let is_hex = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
            assert!(hash.len() == 64 && hash.bytes().all(is_hex), "{row}");
            assert!(is_known_default(rel, hash) && !is_known_default("etc/x", hash));
        }
        assert!(TRACKED.is_sorted());
    }

    #[test]
    fn the_scripts_that_build_an_update_have_the_same_table() {
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../scripts/lib/stock-configs.sh"
        );
        let argv = ["bash", "-c", "source \"$0\" && stock_configs_py", script];
        let code = cz_os::run::output(&argv).unwrap();
        let mut rel = "";
        let mut theirs = Vec::new();
        for text in code.lines().filter_map(|line| line.split('"').nth(1)) {
            match text.contains('/') {
                true => rel = text,
                false => theirs.push((rel, text)),
            }
        }
        let rows = KNOWN_DEFAULTS.lines().filter(|row| !row.starts_with('#'));
        let mut ours: Vec<_> = rows.map(|row| row.split_once('\t').unwrap()).collect();
        ours.sort();
        theirs.sort();
        assert!(theirs.len() > 10);
        assert_eq!(ours, theirs);
    }

    #[test]
    fn records_of_every_release_can_be_read() {
        let text = "f\t0644\tab\t3\t5\tusr/bin/a\nl\t0777\tcd\t4\t6\tusr/bin/b\n\
                    etc/c\t1\t2\nc\tx\ty\t1\t2\td\n/etc/d\t7\t8\tef\nbad\t1\n\nx\ty\tz\n";
        let record = parse_record(text);
        let installed = |entry: Option<&str>, hash: Option<&str>, size, mtime| Installed {
            entry: entry.map(str::to_string),
            hash: hash.map(str::to_string),
            size,
            mtime,
        };
        assert_eq!(record.len(), 4);
        assert_eq!(
            record["usr/bin/a"],
            installed(Some("f\t0644\tab"), Some("ab"), 3, 5)
        );
        assert_eq!(
            record["usr/bin/b"],
            installed(Some("l\t0777\tcd"), Some("cd"), 4, 6)
        );
        assert_eq!(record["etc/c"], installed(None, None, 1, 2));
        assert_eq!(record["etc/d"], installed(None, Some("ef"), 7, 8));
    }

    /// Each row: the file now, the hash from the last update, the hash in this one.
    #[test]
    fn an_edit_is_never_replaced() {
        let folder = std::env::temp_dir().join(format!("cz-ota-configs-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("gpsd");
        let hash_of = |text: &str| {
            fs::write(&path, text).unwrap();
            hash_file(&path).unwrap()
        };
        let (mine, first, second) = (hash_of("mine"), hash_of("first"), hash_of("second"));
        assert_eq!(
            first,
            "a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e"
        );
        let old = |hash: &str| parse_record(&format!("{GPSD}\t1\t2\t{hash}\n"));
        for (now, before, new, want) in [
            ("first", Some(&first), &second, Decision::Install),
            ("first", Some(&first), &first, Decision::Install),
            ("mine", Some(&first), &second, Decision::Beside),
            ("mine", Some(&first), &first, Decision::Keep),
            ("mine", Some(&first), &mine, Decision::Keep),
            ("mine", None, &second, Decision::Beside),
            ("mine", None, &known(GPSD).to_string(), Decision::Keep),
            ("mine", None, &mine, Decision::Install),
        ] {
            fs::write(&path, now).unwrap();
            let record = before.map(|hash| old(hash));
            let before = record.as_ref().map(|record| &record[GPSD]);
            assert_eq!(
                decide(GPSD, &path, before, new).unwrap(),
                want,
                "{now} {before:?} {new}"
            );
        }
        fs::remove_file(&path).unwrap();
        assert_eq!(
            decide(GPSD, &path, None, &first).unwrap(),
            Decision::Install
        );
        symlink("elsewhere", &path).unwrap();
        for (before, new, want) in [
            (Some(&first), &second, Decision::Beside),
            (Some(&first), &first, Decision::Keep),
            (None, &second, Decision::Beside),
            (None, &known(GPSD).to_string(), Decision::Keep),
        ] {
            let record = before.map(|hash| old(hash));
            let before = record.as_ref().map(|record| &record[GPSD]);
            assert_eq!(decide(GPSD, &path, before, new).unwrap(), want);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_retired_file_goes_away_only_without_an_edit() {
        let folder = std::env::temp_dir().join(format!("cz-ota-retired-{}", std::process::id()));
        fs::create_dir_all(folder.join("dir")).unwrap();
        let path = folder.join("file");
        fs::write(&path, "first").unwrap();
        let first = hash_file(&path).unwrap();
        let ours = parse_record(&format!("x\t1\t2\t{first}\n"));
        let other = parse_record("x\t1\t2\tab\n");
        let moved = MOVED_FROM_ETC[0];
        for (rel, record, want) in [
            ("usr/bin/tool", None, Retired::Remove),
            ("etc/udev/rules.d/x", Some(&ours), Retired::Remove),
            ("etc/udev/rules.d/x", Some(&other), Retired::Save),
            ("etc/udev/rules.d/x", None, Retired::Save),
            (moved, Some(&ours), Retired::Remove),
            (moved, Some(&other), Retired::Keep),
            (GPSD, Some(&ours), Retired::Remove),
            (GPSD, Some(&other), Retired::Keep),
            (GPSD, None, Retired::Keep),
        ] {
            let old = record.map(|record| &record["x"]);
            assert_eq!(retire(rel, &path, old).unwrap(), want, "{rel} {old:?}");
        }
        assert_eq!(
            retire("usr/none", &folder.join("none"), None).unwrap(),
            Retired::Keep
        );
        assert_eq!(
            retire("usr/dir", &folder.join("dir"), None).unwrap(),
            Retired::Keep
        );
        let link = folder.join("link");
        symlink("/dev/null", &link).unwrap();
        assert_eq!(
            retire("etc/systemd/system/x.service", &link, None).unwrap(),
            Retired::Keep
        );
        assert_eq!(retire("etc/udev/x", &link, None).unwrap(), Retired::Remove);
        fs::remove_dir_all(folder).unwrap();
    }
}
