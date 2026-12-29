//! Puts files in their places and takes them away. The programs that do this, and all others,
//! run from the same files, so nothing is ever written into a file that is there: a new file
//! takes the name with one rename, and a running program keeps the old one.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use cz_os::files;

use crate::configs::{self, Decision, Record, Retired, KEEP_IF_PRESENT, TRACKED};
use crate::plan::{self, BUNDLE_LIST};
use crate::{at, Result, Updater};

pub const NEW_DEFAULTS: &str = "last-cz-new.list";
/// The `.cz-save` files of all updates.
pub const SAVED: &str = "saved-configs.list";
pub const PRESENT: &str = "FILELIST.present";
pub const STOCK: &str = "ADDED.files";
pub const ADDED: &str = "NEWLY_ADDED.list";
pub const OLD_RECORD: &str = "PREV_INSTALLED.files";

/// Moves a file or a link. On another file system it goes next to its place first.
pub fn place(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    match fs::rename(from, to) {
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
        done => return done,
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let near = to.with_file_name(format!(".{name}.ota.{}", std::process::id()));
    files::remove(&near)?;
    let copied = if from.is_symlink() {
        fs::read_link(from).and_then(|target| symlink(target, &near))
    } else {
        fs::copy(from, &near).and_then(|_| {
            // The copy has no setuid bit.
            fs::set_permissions(&near, fs::metadata(from)?.permissions())?;
            File::open(&near)?.sync_all()
        })
    };
    let done = copied.and_then(|()| fs::rename(&near, to));
    if done.is_err() {
        let _ = fs::remove_file(&near);
    }
    done
}

/// Points a link somewhere else, without a moment in which it is not there.
pub fn link(target: &str, path: &Path) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let near = path.with_file_name(format!(".{name}.ota.{}", std::process::id()));
    files::remove(&near)?;
    symlink(target, &near)?;
    place(&near, path)
}

pub fn sync(folder: &Path) {
    if let Ok(folder) = File::open(folder) {
        // SAFETY: an open descriptor.
        unsafe { libc::syncfs(folder.as_raw_fd()) };
    }
}

/// The links come last, so that none points to a file that is not there yet.
fn links_last(folder: &Path, mut list: Vec<String>) -> Vec<String> {
    list.retain(|rel| folder.join(rel).symlink_metadata().is_ok());
    list.sort_by_key(|rel| folder.join(rel).is_symlink());
    list
}

pub fn install(ota: &Updater, staging: &Path) -> Result {
    let list = plan::read_list(&staging.join(BUNDLE_LIST));
    let record = plan::read_record(ota);
    let obsolete = plan::obsolete(ota, &list);
    let is_in_the_way = |old: &&String| {
        let mut new = list.iter().filter_map(|rel| rel.strip_prefix(old.as_str()));
        new.any(|rest| rest.starts_with('/'))
    };
    for rel in obsolete.iter().filter(is_in_the_way) {
        prune(ota, rel, &record);
    }
    sync(staging);
    let mut new_defaults = String::new();
    for rel in links_last(staging, list) {
        let (from, mut to) = (staging.join(&rel), ota.at(&rel));
        if KEEP_IF_PRESENT.contains(&rel.as_str()) && to.symlink_metadata().is_ok()
            || configs::is_masked(&rel, &to)
        {
            continue;
        }
        if TRACKED.contains(&rel.as_str()) {
            let hash = configs::hash(&from).map_err(at(&from))?;
            match configs::decide(&rel, &to, record.get(&rel), &hash).map_err(at(&to))? {
                Decision::Install => {}
                Decision::Keep => continue,
                Decision::Beside => {
                    let name = configs::beside(&rel, ".cz-new");
                    new_defaults += &format!("/{name}\n");
                    to = ota.at(&name);
                }
            }
        }
        place(&from, &to).map_err(at(&to))?;
    }
    for rel in &obsolete {
        prune(ota, rel, &record);
    }
    let path = ota.state(NEW_DEFAULTS);
    match new_defaults.is_empty() {
        true => files::remove(&path),
        false => fs::write(&path, new_defaults),
    }
    .map_err(at(&path))
}

/// A file that cannot go away does no harm.
fn prune(ota: &Updater, rel: &str, record: &Record) {
    let path = ota.at(rel);
    let _ = match configs::retire(rel, &path, record.get(rel)) {
        Ok(Retired::Remove) => fs::remove_file(&path),
        Ok(Retired::Save) => save(ota, rel, &path),
        Ok(Retired::Keep) | Err(_) => Ok(()),
    };
}

fn save(ota: &Updater, rel: &str, path: &Path) -> io::Result<()> {
    let name = configs::beside(rel, ".cz-save");
    // Some folders run every executable file in them.
    let mut mode = fs::metadata(path)?.permissions();
    mode.set_mode(mode.mode() & 0o7666);
    fs::set_permissions(path, mode)?;
    fs::rename(path, ota.at(&name))?;
    let mut list = File::options()
        .append(true)
        .create(true)
        .open(ota.state(SAVED))?;
    writeln!(list, "/{name}")
}

/// Puts back what the last update replaced, and removes what it added. It goes on after an error,
/// because most of the old release is better than half of it.
pub fn restore(ota: &Updater, backup: &Path) -> Result {
    let mut done = Ok(());
    let mut keep_first = |result: io::Result<()>, path: &Path| {
        if let (Err(e), true) = (result, done.is_ok()) {
            done = Err(at(path)(e));
        }
    };
    let new_defaults = ota.state(NEW_DEFAULTS);
    for rel in plan::read_list(&new_defaults) {
        if rel.ends_with(".cz-new") {
            let _ = fs::remove_file(ota.at(&rel));
        }
    }
    let _ = fs::remove_file(new_defaults);

    let record = plan::read_record(ota);
    sync(backup);
    for rel in links_last(backup, plan::read_list(&backup.join(PRESENT))) {
        let (from, to) = (backup.join(&rel), ota.at(&rel));
        if KEEP_IF_PRESENT.contains(&rel.as_str()) && to.symlink_metadata().is_ok() {
            continue;
        }
        match configs::is_newer_than_backup(&rel, &to, record.get(&rel)) {
            Ok(false) => {}
            Ok(true) => continue,
            Err(e) => {
                keep_first(Err(e), &to);
                continue;
            }
        }
        let saved = ota.at(&configs::beside(&rel, ".cz-save"));
        if is_same_file(&saved, &from) {
            let _ = fs::remove_file(saved);
        }
        keep_first(place(&from, &to), &to);
    }
    // Older updaters already wrote the new hashes to installed.files.
    let stock = configs::parse_record(&files::text(backup.join(STOCK)));
    for rel in plan::read_list(&backup.join(ADDED)) {
        let path = ota.at(&rel);
        let remove = || -> io::Result<()> {
            let restored_elsewhere = rel == "etc/chromium.d/50-cz-lowram"
                && !path.is_symlink() && is_same_file(&path, &ota.at("etc/chromium.d/zz-cz-lowram"));
            if !restored_elsewhere && rel.starts_with("etc/") && configs::exists(&path) {
                let hash = stock.get(&rel).or_else(|| record.get(&rel)).and_then(|s| s.hash.as_ref());
                if let Some(hash) = hash {
                    let meta = path.symlink_metadata()?;
                    if (!meta.is_file() && !meta.is_symlink()) || configs::hash(&path)? != *hash {
                        eprintln!("Keeping edited /{rel}");
                        return Ok(());
                    }
                } else if TRACKED.contains(&rel.as_str()) {
                    return Ok(());
                }
            }
            files::remove(&path)
        };
        keep_first(remove(), &path);
    }

    let record: PathBuf = ota.state(plan::RECORD);
    let old_record = backup.join(OLD_RECORD);
    keep_first(
        match old_record.is_file() {
            true => place(&old_record, &record),
            // This one is about the release that is gone. Without it, the next update writes
            // every file.
            false => files::remove(&record),
        },
        &record,
    );
    done
}

fn is_same_file(one: &Path, other: &Path) -> bool {
    let hash = |path: &Path| path.is_file().then(|| configs::hash_file(path).ok())?;
    hash(one).is_some_and(|content| hash(other) == Some(content))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    fn folder(base: &Path, name: &str) -> PathBuf {
        let path = base.join(format!("cz-ota-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_new_file_never_writes_into_the_old_one() {
        let here = folder(&std::env::temp_dir(), "place");
        // Mostly another file system.
        let there = folder(Path::new("/dev/shm"), "place");
        let is_other = fs::metadata(&here).unwrap().dev() != fs::metadata(&there).unwrap().dev();
        assert!(
            is_other || std::env::temp_dir().starts_with("/dev/shm"),
            "the copy is not tested"
        );
        for staging in [&here, &there] {
            let from = staging.join("new");
            let to = here.join("usr/bin/tool");
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::write(&to, "old").unwrap();
            let mut running = File::open(&to).unwrap();
            fs::write(&from, "new").unwrap();
            fs::set_permissions(&from, fs::Permissions::from_mode(0o4750)).unwrap();
            place(&from, &to).unwrap();
            assert_eq!(fs::read(&to).unwrap(), b"new");
            assert_eq!(fs::metadata(&to).unwrap().mode() & 0o7777, 0o4750);
            assert_eq!(io::read_to_string(&mut running).unwrap(), "old");

            // A program takes the place of a link, not of the file behind the link.
            let link = here.join("usr/bin/link");
            symlink("tool", &link).unwrap();
            fs::write(&from, "a program").unwrap();
            place(&from, &link).unwrap();
            assert!(!link.is_symlink());
            assert_eq!(fs::read(&to).unwrap(), b"new");

            fs::remove_file(&from).ok();
            symlink("tool", &from).unwrap();
            place(&from, &link).unwrap();
            assert_eq!(fs::read_link(&link).unwrap(), Path::new("tool"));
            fs::remove_file(link).unwrap();
            fs::remove_file(&from).ok();
            assert_eq!(files::names_in(&here.join("usr/bin")), [to]);
        }
        fs::remove_dir_all(here).unwrap();
        fs::remove_dir_all(there).unwrap();
    }

    #[test]
    fn a_link_comes_after_the_program_that_it_names() {
        let here = folder(&std::env::temp_dir(), "order");
        for name in ["cz-sys", "z"] {
            fs::write(here.join(name), "").unwrap();
        }
        for name in ["cz-ota", "y"] {
            symlink("cz-sys", here.join(name)).unwrap();
        }
        let list = ["cz-ota", "cz-sys", "none", "y", "z"].map(String::from);
        let order = links_last(&here, list.to_vec());
        assert_eq!(order, ["cz-sys", "z", "cz-ota", "y"]);
        fs::remove_dir_all(here).unwrap();
    }

    #[test]
    fn a_link_moves_without_a_gap() {
        let here = folder(&std::env::temp_dir(), "link");
        let path = here.join("wants/x.service");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for target in ["/etc/a", "/etc/b"] {
            link(target, &path).unwrap();
            assert_eq!(fs::read_link(&path).unwrap(), Path::new(target));
        }
        assert_eq!(files::names_in(&here.join("wants")).len(), 1);
        fs::remove_dir_all(here).unwrap();
    }
}
