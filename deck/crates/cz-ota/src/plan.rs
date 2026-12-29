//! Which files an update writes. A file that did not change since the last update stays, and does
//! not go into the backup either.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use cz_os::files;

use crate::configs::{self, Decision, Installed, Record, Retired, KEEP_IF_PRESENT, TRACKED};
use crate::{at, Result, Updater};

/// What the last update installed: the lines of its `FILEHASH.txt`, with the size and the time of
/// each file right after it was written.
pub const RECORD: &str = "installed.files";
pub const LIST: &str = "installed.list";
pub const BUNDLE_LIST: &str = "FILELIST.txt";
pub const BUNDLE_HASHES: &str = "FILEHASH.txt";

pub struct Plan {
    pub changed: Vec<String>,
    pub total: usize,
    /// What is there now and is going to be replaced or removed.
    pub present: Vec<String>,
    pub added: Vec<String>,
    pub added_hashes: String,
}

pub fn read_list(path: &Path) -> Vec<String> {
    let text = files::text(path);
    let lines = text.lines().map(|line| line.trim().trim_start_matches('/'));
    lines
        .filter(|rel| !rel.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn read_record(ota: &Updater) -> Record {
    configs::parse_record(&files::text(ota.state(RECORD)))
}

/// `kind mode hash` for each path.
fn parse_hashes(text: &str) -> BTreeMap<&str, &str> {
    let row = |line| {
        let (at, _) = str::match_indices(line, '\t').nth(2)?;
        Some((&line[at + 1..], &line[..at]))
    };
    text.lines().filter_map(row).collect()
}

/// What the last update had and this one does not. Drivers stay: an update for another kernel has
/// none for the one that runs here.
pub fn obsolete(ota: &Updater, new: &[String]) -> BTreeSet<String> {
    let mut old: BTreeSet<_> = read_list(&ota.state(LIST)).into_iter().collect();
    for rel in new {
        old.remove(rel);
    }
    old.retain(|rel| !configs::is_never_pruned(rel) && !rel.starts_with("usr/lib/modules/"));
    old
}

impl Plan {
    /// `staging` has the two lists of the new update. A file without a hash is written, and with
    /// `CZ_OTA_FULL=1` every file.
    pub fn make(ota: &Updater, staging: &Path) -> Result<Plan> {
        let list = read_list(&staging.join(BUNDLE_LIST));
        let text = files::text(staging.join(BUNDLE_HASHES));
        let hashes = parse_hashes(&text);
        let is_full = ota.is_set("CZ_OTA_FULL");
        let record = read_record(ota);

        let mut changed = Vec::new();
        let mut written = Vec::new();
        for rel in &list {
            let path = ota.at(rel);
            let entry = hashes.get(rel.as_str()).copied();
            let next = choose(rel, &path, entry, record.get(rel), is_full).map_err(at(&path))?;
            let to = match next {
                Decision::Keep => continue,
                Decision::Install => rel.clone(),
                Decision::Beside => configs::beside(rel, ".cz-new"),
            };
            changed.push(rel.clone());
            written.push(to);
        }

        let mut present = BTreeSet::new();
        for rel in obsolete(ota, &list) {
            let path = ota.at(&rel);
            let next = configs::retire(&rel, &path, record.get(&rel)).map_err(at(&path))?;
            if next != Retired::Keep {
                present.insert(rel);
            }
        }
        let is_there = |rel: &String| configs::exists(&ota.at(rel));
        // A pre-existing directory blocks installation. It never belongs to the update.
        written.retain(|rel| !ota.at(rel).symlink_metadata().is_ok_and(|m| m.is_dir()));
        let (old, added): (Vec<_>, Vec<_>) = written.into_iter().partition(is_there);
        present.extend(old);
        let mut added_hashes = String::new();
        for rel in added.iter().filter(|rel| rel.starts_with("etc/")) {
            if let Some(entry) = hashes.get(rel.as_str()) {
                added_hashes += &format!("{entry}\t0\t0\t{rel}\n");
            }
        }
        Ok(Plan {
            changed,
            total: list.len(),
            present: present.into_iter().collect(),
            added,
            added_hashes,
        })
    }

    /// What to take out of the archive, or nothing for all of it. `tar` compares each file with
    /// each name, so for more than half of the files everything is faster.
    pub fn members(&self) -> Option<String> {
        if self.changed.len() * 2 >= self.total {
            return None;
        }
        let names = [BUNDLE_LIST, BUNDLE_HASHES].into_iter();
        let names = names.chain(self.changed.iter().map(String::as_str));
        Some(names.map(|rel| format!("./{rel}\n")).collect())
    }
}

/// `entry` is the kind, the mode and the hash in the new update.
fn choose(
    rel: &str,
    path: &Path,
    entry: Option<&str>,
    old: Option<&Installed>,
    is_full: bool,
) -> std::io::Result<Decision> {
    if configs::is_masked(rel, path)
        || !is_full && KEEP_IF_PRESENT.contains(&rel) && configs::exists(path)
    {
        return Ok(Decision::Keep);
    }
    let Some(entry) = entry else {
        return Ok(Decision::Install);
    };
    let hash = entry.rsplit('\t').next().unwrap_or_default();
    let is_tracked = TRACKED.contains(&rel);
    if is_tracked {
        let next = configs::decide(rel, path, old, hash)?;
        if next != Decision::Install {
            return Ok(next);
        }
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(Decision::Install);
    };
    let is_same = if entry.starts_with('l') {
        meta.is_symlink() && configs::hash(path)? == hash
    } else {
        meta.is_file() && entry.split('\t').nth(1) == Some(configs::mode(&meta).as_str())
    };
    // The size and the time say that nobody changed the file since. A config file is small enough
    // to read it.
    let is_ours = match old.filter(|old| old.entry.as_deref() == Some(entry)) {
        _ if is_tracked => configs::hash(path)? == hash,
        Some(_) if meta.is_symlink() => true,
        Some(old) => (meta.len(), configs::mtime(&meta)) == (old.size, old.mtime),
        None => false,
    };
    Ok(match !is_full && is_same && is_ours {
        true => Decision::Keep,
        false => Decision::Install,
    })
}

pub fn write_record(ota: &Updater, staging: &Path) -> Result {
    let path = ota.state(RECORD);
    let text = files::text(staging.join(BUNDLE_HASHES));
    if text.is_empty() {
        return Ok(files::remove(&path)?);
    }
    let mut out = String::new();
    for (rel, entry) in parse_hashes(&text) {
        if let Ok(meta) = fs::symlink_metadata(ota.at(rel)) {
            let (size, mtime) = (meta.len(), configs::mtime(&meta));
            out += &format!("{entry}\t{size}\t{mtime}\t{rel}\n");
        }
    }
    files::rewrite(&path, out.as_bytes(), 0o644).map_err(at(&path))
}
