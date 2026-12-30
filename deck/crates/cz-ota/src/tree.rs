//! Puts files in their places and takes them away strictly according to the persisted mutation
//! plan. The programs that do this, and all others, run from the same files, so nothing is ever
//! written into a file that is there: a new file takes the name with one rename, and a running
//! program keeps the old one.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{fchown, lchown, symlink, PermissionsExt};
use std::path::{Path, PathBuf};

use cz_os::files;

use crate::configs::{self, Decision, Record, Retired, KEEP_IF_PRESENT, TRACKED};
use crate::plan::{
    self, ActionKind, DestState, Existing, Mutation, ObjKind, RollbackCover, BUNDLE_LIST, PLAN_FILE,
};
use crate::{at, Result, Stop, Updater};

pub const NEW_DEFAULTS: &str = "last-cz-new.list";
/// The `.cz-save` files of all updates.
pub const SAVED: &str = "saved-configs.list";
pub const PRESENT: &str = "FILELIST.present";
pub const STOCK: &str = "ADDED.files";
pub const ADDED: &str = "NEWLY_ADDED.list";
pub const OLD_RECORD: &str = "PREV_INSTALLED.files";
pub const MASKED_UNITS: &str = "masked-units.list";
pub const CHANGED_PATHS: &str = "changed-paths.list";

#[derive(Default)]
pub struct RestoreChanges {
    pub paths: Vec<String>,
}

/// Moves a file or a link. On another file system it goes next to its place first.
pub fn place(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    let is_link = fs::symlink_metadata(from)?.file_type().is_symlink();
    match fs::rename(from, to) {
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
        done => return done,
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let near = to.with_file_name(format!(".{name}.ota.{}", std::process::id()));
    files::remove(&near)?;
    let copied = if is_link {
        let meta = fs::symlink_metadata(from)?;
        fs::read_link(from).and_then(|target| {
            symlink(target, &near)?;
            use std::os::unix::fs::MetadataExt;
            let _ = lchown(&near, Some(meta.uid()), Some(meta.gid()));
            Ok(())
        })
    } else {
        fs::copy(from, &near).and_then(|_| {
            let meta = fs::symlink_metadata(from)?;
            let file = File::open(&near)?;
            use std::os::unix::fs::MetadataExt;
            let _ = fchown(&file, Some(meta.uid()), Some(meta.gid()));
            // Set permissions after fchown so setuid/setgid bits are preserved.
            fs::set_permissions(&near, meta.permissions())?;
            file.sync_all()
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

pub fn sync_checked(folder: &Path) -> Result {
    files::syncfs_checked(folder).map_err(at(folder))
}

/// The links come last, so that none points to a file that is not there yet.
fn links_last(folder: &Path, mut list: Vec<String>) -> Vec<String> {
    list.retain(|rel| folder.join(rel).symlink_metadata().is_ok());
    list.sort_by_key(|rel| {
        folder
            .join(rel)
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
    });
    list
}

fn verify_staged_source(staging: &Path, m: &Mutation) -> Result {
    let from = staging.join(&m.rel);
    let state = plan::inspect_dest(staging, &m.rel, &BTreeSet::new()).map_err(at(&from))?;
    let DestState::Present(staged) = state else {
        return Err(Stop(
            1,
            format!("Staged payload entry missing or invalid: {}", m.rel),
        ));
    };
    if let Some(want_kind) = m.new_kind {
        if staged.kind != want_kind {
            return Err(Stop(
                1,
                format!(
                    "Staged kind mismatch for {} ({} != {})",
                    m.rel,
                    staged.kind.as_str(),
                    want_kind.as_str()
                ),
            ));
        }
    }
    if m.new_digest != "-" && staged.digest != m.new_digest {
        return Err(Stop(
            1,
            format!(
                "Staged digest mismatch for {} ({} != {})",
                m.rel, staged.digest, m.new_digest
            ),
        ));
    }
    match staged.kind {
        ObjKind::File => {
            let file = files::open_below(staging, Path::new(&m.rel)).map_err(at(&from))?;
            if (staged.uid, staged.gid) != (m.want_uid, m.want_gid) {
                fchown(&file, Some(m.want_uid), Some(m.want_gid)).map_err(at(&from))?;
            }
            let mode = if m.new_kind.is_some() {
                m.new_mode
            } else {
                staged.mode
            };
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(at(&from))?;
        }
        ObjKind::Symlink => {
            if (staged.uid, staged.gid) != (m.want_uid, m.want_gid) {
                lchown(&from, Some(m.want_uid), Some(m.want_gid)).map_err(at(&from))?;
            }
        }
        ObjKind::Special => {
            return Err(Stop(
                1,
                format!("Unsupported special file in staged payload: {}", m.rel),
            ));
        }
    }
    Ok(())
}

fn verify_dest_identity(ota: &Updater, dest_rel: &str, expected: Option<&Existing>) -> Result {
    let dest = ota.at(dest_rel);
    let state = plan::inspect_dest(&ota.root, dest_rel, &BTreeSet::new()).map_err(at(&dest))?;
    match (expected, state) {
        (None, DestState::Missing | DestState::Directory) => Ok(()),
        (None, DestState::Present(_)) => Err(Stop(
            1,
            format!(
                "{}: destination appeared unexpectedly during update",
                dest.display()
            ),
        )),
        (Some(want), DestState::Present(now)) => {
            if now.kind != want.kind || (now.dev, now.ino) != (want.dev, want.ino) {
                return Err(Stop(
                    1,
                    format!(
                        "{}: destination changed between plan and commit",
                        dest.display()
                    ),
                ));
            }
            if want.digest != "-" && now.digest != want.digest {
                return Err(Stop(
                    1,
                    format!(
                        "{}: destination content modified between plan and commit",
                        dest.display()
                    ),
                ));
            }
            Ok(())
        }
        (Some(_), _) => Err(Stop(
            1,
            format!(
                "{}: destination disappeared between plan and commit",
                dest.display()
            ),
        )),
    }
}

fn apply_metadata_only(
    root: &Path,
    dest_rel: &str,
    expect_dev_ino: Option<(u64, u64)>,
    expect_digest: &str,
    mode: u32,
    uid: u32,
    gid: u32,
) -> io::Result<()> {
    let (parent, leaf) = files::open_parent_below(root, Path::new(dest_rel))?;
    let flags =
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY;
    // SAFETY: `parent` is an open directory fd and `leaf` is NUL-terminated.
    let file = unsafe {
        let fd = libc::openat(parent.as_raw_fd(), leaf.as_ptr(), flags);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_fd(fd)
    };
    // SAFETY: `file` is an open fd and `st` is zeroed.
    let st = unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(file.as_raw_fd(), &mut st) != 0 {
            return Err(io::Error::last_os_error());
        }
        st
    };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    if let Some((dev, ino)) = expect_dev_ino {
        if (st.st_dev, st.st_ino) != (dev, ino) {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
    }
    let fd_dup = file.try_clone()?;
    let actual_digest = configs::hash_open_file(fd_dup)?;
    if expect_digest != "-" && actual_digest != expect_digest {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "file content changed before metadata update",
        ));
    }
    if (st.st_uid, st.st_gid) != (uid, gid) {
        fchown(&file, Some(uid), Some(gid))?;
    }
    // fchmod after fchown so setuid/setgid bits are never cleared by ownership change.
    // SAFETY: `file` is a verified regular-file fd.
    let rc = unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    file.sync_all()
}

pub fn install(ota: &Updater, staging: &Path) -> Result {
    let plan_path = staging.join(PLAN_FILE);
    if !plan_path.is_file() {
        return install_legacy_without_plan(ota, staging);
    }
    let mutations = plan::parse_mutations(&files::text(&plan_path))?;

    let added_paths: Vec<&str> = mutations
        .iter()
        .filter(|m| matches!(m.action, ActionKind::Add | ActionKind::InstallBeside))
        .map(|m| m.dest.as_str())
        .collect();
    let is_in_the_way = |old: &str| {
        added_paths
            .iter()
            .filter_map(|dest| dest.strip_prefix(old))
            .any(|rest| rest.starts_with('/'))
    };

    let mut retired_early = BTreeSet::new();
    for m in &mutations {
        if matches!(m.action, ActionKind::Retire | ActionKind::RetireAndSave)
            && is_in_the_way(&m.rel)
        {
            execute_retire(ota, m)?;
            retired_early.insert(m.rel.as_str());
        }
    }

    sync_checked(staging)?;
    let mut new_defaults = String::new();

    let is_symlink_mutation = |m: &Mutation| {
        m.new_kind == Some(ObjKind::Symlink)
            || (m.new_kind.is_none()
                && staging
                    .join(&m.rel)
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_symlink()))
    };

    for pass_symlinks in [false, true] {
        for m in &mutations {
            match m.action {
                ActionKind::Keep | ActionKind::Retire | ActionKind::RetireAndSave => continue,
                ActionKind::MetadataOnly => {
                    if pass_symlinks {
                        continue;
                    }
                    let dest = ota.at(&m.dest);
                    let dev_ino = m.orig.as_ref().map(|o| (o.dev, o.ino));
                    apply_metadata_only(
                        &ota.root,
                        &m.dest,
                        dev_ino,
                        &m.new_digest,
                        m.new_mode,
                        m.want_uid,
                        m.want_gid,
                    )
                    .map_err(at(&dest))?;
                }
                ActionKind::Add | ActionKind::Replace | ActionKind::InstallBeside => {
                    if is_symlink_mutation(m) != pass_symlinks {
                        continue;
                    }
                    verify_staged_source(staging, m)?;
                    verify_dest_identity(ota, &m.dest, m.orig.as_ref())?;
                    let from = staging.join(&m.rel);
                    let to = ota.at(&m.dest);
                    place(&from, &to).map_err(at(&to))?;
                    if m.action == ActionKind::InstallBeside {
                        new_defaults += &format!("/{}\n", m.dest);
                    }
                }
            }
        }
    }

    for m in &mutations {
        if matches!(m.action, ActionKind::Retire | ActionKind::RetireAndSave)
            && !retired_early.contains(m.rel.as_str())
        {
            execute_retire(ota, m)?;
        }
    }

    let path = ota.state(NEW_DEFAULTS);
    match new_defaults.is_empty() {
        true => files::remove(&path),
        false => files::rewrite(&path, new_defaults.as_bytes(), 0o644),
    }
    .map_err(at(&path))?;

    sync_checked(&ota.root)
}

fn execute_retire(ota: &Updater, m: &Mutation) -> Result {
    verify_dest_identity(ota, &m.rel, m.orig.as_ref())?;
    let path = ota.at(&m.rel);
    match m.action {
        ActionKind::Retire => files::remove(&path).map_err(at(&path)),
        ActionKind::RetireAndSave => save(ota, &m.rel, &path).map_err(at(&path)),
        _ => Ok(()),
    }
}

fn install_legacy_without_plan(ota: &Updater, staging: &Path) -> Result {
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
    sync_checked(staging)?;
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
        false => files::rewrite(&path, new_defaults.as_bytes(), 0o644),
    }
    .map_err(at(&path))
}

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
    let mut mode = fs::symlink_metadata(path)?.permissions();
    mode.set_mode(mode.mode() & 0o7666);
    fs::set_permissions(path, mode)?;
    fs::rename(path, ota.at(&name))?;
    let mut list = File::options()
        .append(true)
        .create(true)
        .open(ota.state(SAVED))?;
    writeln!(list, "/{name}")?;
    list.sync_all()
}

/// Puts back what the last update replaced, reverts `METADATA_ONLY` edits, and removes what it
/// added. It goes on after an error, because most of the old release is better than half of it.
pub fn restore(
    ota: &Updater,
    backup: &Path,
    persisted_plan: Option<&[Mutation]>,
) -> Result<RestoreChanges> {
    let mut done = Ok(());
    let mut changed_paths = BTreeSet::new();
    let mut keep_first = |result: io::Result<()>, path: &Path| {
        if let (Err(e), true) = (result, done.is_ok()) {
            done = Err(at(path)(e));
        }
    };
    let new_defaults = ota.state(NEW_DEFAULTS);
    for rel in plan::read_list(&new_defaults) {
        if rel.ends_with(".cz-new") {
            let _ = fs::remove_file(ota.at(&rel));
            changed_paths.insert(rel);
        }
    }
    let _ = fs::remove_file(new_defaults);

    let record = plan::read_record(ota);
    keep_first(files::syncfs_checked(backup), backup);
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
        changed_paths.insert(rel);
    }

    if let Some(mutations) = persisted_plan {
        for m in mutations {
            if m.action == ActionKind::MetadataOnly && m.rollback == RollbackCover::RestoreMetadata
            {
                if let Some(orig) = &m.orig {
                    let dest = ota.at(&m.dest);
                    if let Ok(DestState::Present(now)) =
                        plan::inspect_dest(&ota.root, &m.dest, &BTreeSet::new())
                    {
                        if now.kind == ObjKind::File && now.digest == m.new_digest {
                            keep_first(
                                apply_metadata_only(
                                    &ota.root,
                                    &m.dest,
                                    Some((now.dev, now.ino)),
                                    &m.new_digest,
                                    orig.mode,
                                    orig.uid,
                                    orig.gid,
                                ),
                                &dest,
                            );
                            changed_paths.insert(m.dest.clone());
                        }
                    }
                }
            }
        }
    }

    // Older updaters already wrote the new hashes to installed.files.
    let stock = configs::parse_record(&files::text(backup.join(STOCK)));
    for rel in plan::read_list(&backup.join(ADDED)) {
        let path = ota.at(&rel);
        let remove = || -> io::Result<()> {
            let restored_elsewhere = rel == "etc/chromium.d/50-cz-lowram"
                && !path.is_symlink()
                && is_same_file(&path, &ota.at("etc/chromium.d/zz-cz-lowram"));
            if !restored_elsewhere && rel.starts_with("etc/") && configs::exists(&path) {
                let hash = stock
                    .get(&rel)
                    .or_else(|| record.get(&rel))
                    .and_then(|s| s.hash.as_ref());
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
        changed_paths.insert(rel);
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
    if done.is_ok() {
        sync_checked(&ota.root)?;
    }
    done.map(|()| RestoreChanges {
        paths: changed_paths.into_iter().collect(),
    })
}

fn is_same_file(one: &Path, other: &Path) -> bool {
    let hash = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_file())
            .then(|| configs::hash_file(path).ok())?
    };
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
