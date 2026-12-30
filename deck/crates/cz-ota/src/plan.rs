//! Authoritative mutation planning for an OTA update.
//!
//! Destinations are inspected without following symlinks so same-size timestamp-restored edits,
//! mode or ownership drift, and symlink swaps cannot escape verification.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;

use cz_os::files;

use crate::configs::{self, Decision, Installed, Record, Retired, KEEP_IF_PRESENT, TRACKED};
use crate::{at, Result, Stop, Updater};

/// What the last update installed: the lines of its `FILEHASH.txt`, with the size and the time of
/// each file right after it was written.
pub const RECORD: &str = "installed.files";
pub const LIST: &str = "installed.list";
pub const BUNDLE_LIST: &str = "FILELIST.txt";
pub const BUNDLE_HASHES: &str = "FILEHASH.txt";
pub const PLAN_FILE: &str = "mutation.plan";
const PLAN_HEADER: &str = "# cz-ota-plan v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjKind {
    File,
    Symlink,
    Special,
}

impl ObjKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "f",
            Self::Symlink => "l",
            Self::Special => "s",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "f" => Some(Self::File),
            "l" => Some(Self::Symlink),
            "s" => Some(Self::Special),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionKind {
    Keep,
    Add,
    Replace,
    MetadataOnly,
    InstallBeside,
    Retire,
    RetireAndSave,
}

impl ActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "KEEP",
            Self::Add => "ADD",
            Self::Replace => "REPLACE",
            Self::MetadataOnly => "METADATA_ONLY",
            Self::InstallBeside => "INSTALL_BESIDE",
            Self::Retire => "RETIRE",
            Self::RetireAndSave => "RETIRE_AND_SAVE",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "KEEP" => Some(Self::Keep),
            "ADD" => Some(Self::Add),
            "REPLACE" => Some(Self::Replace),
            "METADATA_ONLY" => Some(Self::MetadataOnly),
            "INSTALL_BESIDE" => Some(Self::InstallBeside),
            "RETIRE" => Some(Self::Retire),
            "RETIRE_AND_SAVE" => Some(Self::RetireAndSave),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RollbackCover {
    None,
    Backup,
    RemoveAdded,
    RestoreMetadata,
    RestoreBesideReplaced,
    RemoveBesideAdded,
    RestoreSaved,
}

impl RollbackCover {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Backup => "BACKUP",
            Self::RemoveAdded => "REMOVE_ADDED",
            Self::RestoreMetadata => "RESTORE_METADATA",
            Self::RestoreBesideReplaced => "RESTORE_BESIDE_REPLACED",
            Self::RemoveBesideAdded => "REMOVE_BESIDE_ADDED",
            Self::RestoreSaved => "RESTORE_SAVED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "NONE" => Some(Self::None),
            "BACKUP" => Some(Self::Backup),
            "REMOVE_ADDED" => Some(Self::RemoveAdded),
            "RESTORE_METADATA" => Some(Self::RestoreMetadata),
            "RESTORE_BESIDE_REPLACED" => Some(Self::RestoreBesideReplaced),
            "REMOVE_BESIDE_ADDED" => Some(Self::RemoveBesideAdded),
            "RESTORE_SAVED" => Some(Self::RestoreSaved),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Existing {
    pub kind: ObjKind,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub dev: u64,
    pub ino: u64,
    pub digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DestState {
    Missing,
    Directory,
    Present(Existing),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mutation {
    pub action: ActionKind,
    pub rollback: RollbackCover,
    pub rel: String,
    pub dest: String,
    pub new_kind: Option<ObjKind>,
    pub new_mode: u32,
    pub want_uid: u32,
    pub want_gid: u32,
    pub new_digest: String,
    pub orig: Option<Existing>,
}

pub struct Plan {
    pub bundle_list: Vec<String>,
    pub mutations: Vec<Mutation>,
    pub changed: Vec<String>,
    pub extract_list: Vec<String>,
    pub total: usize,
    pub present: Vec<String>,
    pub added: Vec<String>,
    pub added_hashes: String,
    pub masked_units: Vec<String>,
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

fn parse_hash_entry(entry: &str) -> Option<(ObjKind, u32, &str)> {
    let mut parts = entry.split('\t');
    let kind = ObjKind::parse(parts.next()?)?;
    let mode_col = parts.next()?;
    let mode = match (kind, mode_col) {
        (ObjKind::Symlink, "-") => 0o777,
        _ => u32::from_str_radix(mode_col, 8).ok()?,
    };
    let digest = parts.next()?;
    if parts.next().is_some() || digest.len() != 64 {
        return None;
    }
    Some((kind, mode, digest))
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

pub fn readlink_at(parent: &File, leaf: &CString) -> io::Result<Vec<u8>> {
    let mut size = 256usize;
    loop {
        let mut buf = vec![0u8; size];
        // SAFETY: `parent` is an open directory fd, `leaf` is NUL-terminated, `buf` has `size` bytes.
        let n = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                leaf.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = n as usize;
        if n < size {
            buf.truncate(n);
            return Ok(buf);
        }
        if size >= 65536 {
            return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
        }
        size *= 2;
    }
}

pub fn inspect_dest(
    root: &Path,
    rel: &str,
    retiring_ancestors: &BTreeSet<String>,
) -> io::Result<DestState> {
    let (parent, leaf) = match files::open_parent_below(root, Path::new(rel)) {
        Ok(pair) => pair,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(DestState::Missing),
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => {
            let has_retiring_ancestor = retiring_ancestors.iter().any(|old| {
                rel.strip_prefix(old.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            });
            return Ok(if has_retiring_ancestor {
                DestState::Missing
            } else {
                DestState::Directory
            });
        }
        Err(e) => return Err(e),
    };

    // SAFETY: `parent` is an open directory fd, `leaf` is NUL-terminated, `st` is zeroed.
    let st = unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstatat(
            parent.as_raw_fd(),
            leaf.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        ) != 0
        {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::NotFound {
                return Ok(DestState::Missing);
            }
            return Err(err);
        }
        st
    };

    match st.st_mode & libc::S_IFMT {
        libc::S_IFDIR => Ok(DestState::Directory),
        libc::S_IFLNK => {
            let raw_target = readlink_at(&parent, &leaf)?;
            Ok(DestState::Present(Existing {
                kind: ObjKind::Symlink,
                mode: 0o777,
                uid: st.st_uid,
                gid: st.st_gid,
                dev: st.st_dev,
                ino: st.st_ino,
                digest: configs::hash_bytes(&raw_target),
            }))
        }
        libc::S_IFREG => {
            let flags = libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_CLOEXEC
                | libc::O_NOCTTY;
            // SAFETY: `parent` is an open directory fd and `leaf` is NUL-terminated.
            let file = unsafe {
                let fd = libc::openat(parent.as_raw_fd(), leaf.as_ptr(), flags);
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                File::from_raw_fd(fd)
            };
            // SAFETY: `file` is an open fd and `st2` is zeroed.
            let st2 = unsafe {
                let mut st2: libc::stat = std::mem::zeroed();
                if libc::fstat(file.as_raw_fd(), &mut st2) != 0 {
                    return Err(io::Error::last_os_error());
                }
                st2
            };
            if (st2.st_mode & libc::S_IFMT) != libc::S_IFREG
                || (st2.st_dev, st2.st_ino) != (st.st_dev, st.st_ino)
            {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            let digest = configs::hash_open_file(file)?;
            Ok(DestState::Present(Existing {
                kind: ObjKind::File,
                mode: st2.st_mode & 0o7777,
                uid: st2.st_uid,
                gid: st2.st_gid,
                dev: st2.st_dev,
                ino: st2.st_ino,
                digest,
            }))
        }
        _ => Ok(DestState::Present(Existing {
            kind: ObjKind::Special,
            mode: st.st_mode & 0o7777,
            uid: st.st_uid,
            gid: st.st_gid,
            dev: st.st_dev,
            ino: st.st_ino,
            digest: "-".into(),
        })),
    }
}

fn scan_masked_units(root: &Path) -> Vec<String> {
    let dir = root.join("etc/systemd/system");
    let mut masked = Vec::new();
    for path in files::names_in(&dir) {
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
            && fs::read_link(&path).is_ok_and(|to| to == Path::new("/dev/null"))
        {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                masked.push(name.to_string());
            }
        }
    }
    masked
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
        let (want_uid, want_gid) = ota.expected_owner();

        let mut retiring = BTreeSet::new();
        let mut retire_mutations = Vec::new();
        for rel in obsolete(ota, &list) {
            let path = ota.at(&rel);
            let state = inspect_dest(&ota.root, &rel, &BTreeSet::new()).map_err(at(&path))?;
            let DestState::Present(orig) = state else {
                continue;
            };
            let next = configs::retire(&rel, &path, record.get(&rel)).map_err(at(&path))?;
            let (action, rollback, dest) = match next {
                Retired::Keep => continue,
                Retired::Remove => (ActionKind::Retire, RollbackCover::Backup, rel.clone()),
                Retired::Save => (
                    ActionKind::RetireAndSave,
                    RollbackCover::RestoreSaved,
                    configs::beside(&rel, ".cz-save"),
                ),
            };
            retiring.insert(rel.clone());
            retire_mutations.push(Mutation {
                action,
                rollback,
                rel,
                dest,
                new_kind: None,
                new_mode: 0,
                want_uid,
                want_gid,
                new_digest: "-".into(),
                orig: Some(orig),
            });
        }

        let mut mutations = Vec::with_capacity(list.len() + retire_mutations.len());
        let mut changed = Vec::new();
        let mut extract_list = Vec::new();
        let mut present = BTreeSet::new();
        let mut added = Vec::new();

        for m in &retire_mutations {
            present.insert(m.rel.clone());
        }

        for rel in &list {
            let path = ota.at(rel);
            let raw_entry = hashes.get(rel.as_str()).copied();
            let parsed_entry = match raw_entry {
                Some(e) => Some(parse_hash_entry(e).ok_or_else(|| {
                    Stop(1, format!("Invalid FILEHASH.txt entry for {rel}: {e}"))
                })?),
                None => None,
            };

            let state = inspect_dest(&ota.root, rel, &retiring).map_err(at(&path))?;
            let dest_exists = matches!(state, DestState::Present(_));

            if configs::is_masked(rel, &path)
                || (!is_full && KEEP_IF_PRESENT.contains(&rel.as_str()) && dest_exists)
            {
                let (nk, nm, nd) = parsed_entry.map_or((None, 0, "-".to_string()), |(k, m, d)| {
                    (Some(k), m, d.into())
                });
                mutations.push(Mutation {
                    action: ActionKind::Keep,
                    rollback: RollbackCover::None,
                    rel: rel.clone(),
                    dest: rel.clone(),
                    new_kind: nk,
                    new_mode: nm,
                    want_uid,
                    want_gid,
                    new_digest: nd,
                    orig: match state {
                        DestState::Present(o) => Some(o),
                        _ => None,
                    },
                });
                continue;
            }

            if let Some((want_kind, want_mode, want_hash)) = parsed_entry {
                if TRACKED.contains(&rel.as_str()) {
                    let decision = decide_tracked(rel, &path, &state, record.get(rel), want_hash)
                        .map_err(at(&path))?;
                    match decision {
                        Decision::Keep => {
                            mutations.push(Mutation {
                                action: ActionKind::Keep,
                                rollback: RollbackCover::None,
                                rel: rel.clone(),
                                dest: rel.clone(),
                                new_kind: Some(want_kind),
                                new_mode: want_mode,
                                want_uid,
                                want_gid,
                                new_digest: want_hash.into(),
                                orig: match state {
                                    DestState::Present(o) => Some(o),
                                    _ => None,
                                },
                            });
                            continue;
                        }
                        Decision::Beside => {
                            let beside_rel = configs::beside(rel, ".cz-new");
                            let beside_path = ota.at(&beside_rel);
                            let beside_state = inspect_dest(&ota.root, &beside_rel, &retiring)
                                .map_err(at(&beside_path))?;
                            let (rollback, orig) = match beside_state {
                                DestState::Present(o) => {
                                    present.insert(beside_rel.clone());
                                    (RollbackCover::RestoreBesideReplaced, Some(o))
                                }
                                DestState::Missing => {
                                    added.push(beside_rel.clone());
                                    (RollbackCover::RemoveBesideAdded, None)
                                }
                                DestState::Directory => (RollbackCover::None, None),
                            };
                            changed.push(rel.clone());
                            extract_list.push(rel.clone());
                            mutations.push(Mutation {
                                action: ActionKind::InstallBeside,
                                rollback,
                                rel: rel.clone(),
                                dest: beside_rel,
                                new_kind: Some(want_kind),
                                new_mode: want_mode,
                                want_uid,
                                want_gid,
                                new_digest: want_hash.into(),
                                orig,
                            });
                            continue;
                        }
                        Decision::Install => {}
                    }
                }

                match state {
                    DestState::Missing => {
                        changed.push(rel.clone());
                        extract_list.push(rel.clone());
                        added.push(rel.clone());
                        mutations.push(Mutation {
                            action: ActionKind::Add,
                            rollback: RollbackCover::RemoveAdded,
                            rel: rel.clone(),
                            dest: rel.clone(),
                            new_kind: Some(want_kind),
                            new_mode: want_mode,
                            want_uid,
                            want_gid,
                            new_digest: want_hash.into(),
                            orig: None,
                        });
                    }
                    DestState::Directory => {
                        // A pre-existing directory blocks installation and must never be removed
                        // on rollback.
                        changed.push(rel.clone());
                        extract_list.push(rel.clone());
                        mutations.push(Mutation {
                            action: ActionKind::Add,
                            rollback: RollbackCover::None,
                            rel: rel.clone(),
                            dest: rel.clone(),
                            new_kind: Some(want_kind),
                            new_mode: want_mode,
                            want_uid,
                            want_gid,
                            new_digest: want_hash.into(),
                            orig: None,
                        });
                    }
                    DestState::Present(orig) => {
                        let content_matches = orig.kind == want_kind && orig.digest == want_hash;
                        let owner_matches = (orig.uid, orig.gid) == (want_uid, want_gid);
                        let meta_matches = match want_kind {
                            ObjKind::File => orig.mode == want_mode && owner_matches,
                            ObjKind::Symlink => owner_matches,
                            ObjKind::Special => false,
                        };
                        if !is_full && content_matches && meta_matches {
                            mutations.push(Mutation {
                                action: ActionKind::Keep,
                                rollback: RollbackCover::None,
                                rel: rel.clone(),
                                dest: rel.clone(),
                                new_kind: Some(want_kind),
                                new_mode: want_mode,
                                want_uid,
                                want_gid,
                                new_digest: want_hash.into(),
                                orig: Some(orig),
                            });
                        } else if !is_full
                            && want_kind == ObjKind::File
                            && content_matches
                            && !meta_matches
                        {
                            changed.push(rel.clone());
                            mutations.push(Mutation {
                                action: ActionKind::MetadataOnly,
                                rollback: RollbackCover::RestoreMetadata,
                                rel: rel.clone(),
                                dest: rel.clone(),
                                new_kind: Some(want_kind),
                                new_mode: want_mode,
                                want_uid,
                                want_gid,
                                new_digest: want_hash.into(),
                                orig: Some(orig),
                            });
                        } else {
                            changed.push(rel.clone());
                            extract_list.push(rel.clone());
                            present.insert(rel.clone());
                            mutations.push(Mutation {
                                action: ActionKind::Replace,
                                rollback: RollbackCover::Backup,
                                rel: rel.clone(),
                                dest: rel.clone(),
                                new_kind: Some(want_kind),
                                new_mode: want_mode,
                                want_uid,
                                want_gid,
                                new_digest: want_hash.into(),
                                orig: Some(orig),
                            });
                        }
                    }
                }
            } else {
                changed.push(rel.clone());
                extract_list.push(rel.clone());
                match state {
                    DestState::Missing => {
                        added.push(rel.clone());
                        mutations.push(Mutation {
                            action: ActionKind::Add,
                            rollback: RollbackCover::RemoveAdded,
                            rel: rel.clone(),
                            dest: rel.clone(),
                            new_kind: None,
                            new_mode: 0,
                            want_uid,
                            want_gid,
                            new_digest: "-".into(),
                            orig: None,
                        });
                    }
                    DestState::Directory => {
                        mutations.push(Mutation {
                            action: ActionKind::Add,
                            rollback: RollbackCover::None,
                            rel: rel.clone(),
                            dest: rel.clone(),
                            new_kind: None,
                            new_mode: 0,
                            want_uid,
                            want_gid,
                            new_digest: "-".into(),
                            orig: None,
                        });
                    }
                    DestState::Present(orig) => {
                        present.insert(rel.clone());
                        mutations.push(Mutation {
                            action: ActionKind::Replace,
                            rollback: RollbackCover::Backup,
                            rel: rel.clone(),
                            dest: rel.clone(),
                            new_kind: None,
                            new_mode: 0,
                            want_uid,
                            want_gid,
                            new_digest: "-".into(),
                            orig: Some(orig),
                        });
                    }
                }
            }
        }

        mutations.extend(retire_mutations);

        let mut added_hashes = String::new();
        for rel in added.iter().filter(|rel| rel.starts_with("etc/")) {
            if let Some(entry) = hashes.get(rel.as_str()) {
                added_hashes += &format!("{entry}\t0\t0\t{rel}\n");
            }
        }

        Ok(Plan {
            bundle_list: list.clone(),
            mutations,
            changed,
            extract_list,
            total: list.len(),
            present: present.into_iter().collect(),
            added,
            added_hashes,
            masked_units: scan_masked_units(&ota.root),
        })
    }

    /// What to take out of the archive, or nothing for all of it. `tar` compares each file with
    /// each name, so for more than half of the files everything is faster. `tree::install` still
    /// executes only authorized mutations from `mutation.plan`.
    pub fn members(&self) -> Option<String> {
        if self.extract_list.len() * 2 >= self.total {
            return None;
        }
        let names = [BUNDLE_LIST, BUNDLE_HASHES].into_iter();
        let names = names.chain(self.extract_list.iter().map(String::as_str));
        Some(names.map(|rel| format!("./{rel}\n")).collect())
    }

    pub fn mutated_paths(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        for m in &self.mutations {
            if m.action != ActionKind::Keep {
                out.insert(m.dest.clone());
                out.insert(m.rel.clone());
            }
        }
        out.into_iter().collect()
    }

    pub fn serialize(&self) -> String {
        let mut out = format!("{PLAN_HEADER}\n");
        for m in &self.mutations {
            let nk = m.new_kind.map_or("-", ObjKind::as_str);
            let nm = format!("{:04o}", m.new_mode);
            let (ok, om, ouid, ogid, odev, oino, odig) = match &m.orig {
                Some(o) => (
                    o.kind.as_str(),
                    format!("{:04o}", o.mode),
                    o.uid.to_string(),
                    o.gid.to_string(),
                    o.dev.to_string(),
                    o.ino.to_string(),
                    o.digest.as_str(),
                ),
                None => (
                    "-",
                    "-".into(),
                    "-".into(),
                    "-".into(),
                    "-".into(),
                    "-".into(),
                    "-",
                ),
            };
            out += &format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                m.action.as_str(),
                m.rollback.as_str(),
                m.rel,
                m.dest,
                nk,
                nm,
                m.want_uid,
                m.want_gid,
                m.new_digest,
                ok,
                om,
                ouid,
                ogid,
                odev,
                oino,
                odig
            );
        }
        out
    }
}

pub fn parse_mutations(text: &str) -> Result<Vec<Mutation>> {
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return Err(Stop(1, "Empty mutation plan".into()));
    };
    if header.trim() != PLAN_HEADER {
        return Err(Stop(
            1,
            format!("Unsupported mutation plan header: {header}"),
        ));
    }
    let mut out = Vec::new();
    for (idx, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<_> = line.split('\t').collect();
        if cols.len() != 16 {
            return Err(Stop(
                1,
                format!("Corrupt mutation plan at line {}", idx + 2),
            ));
        }
        let bad = || Stop(1, format!("Invalid mutation plan row at line {}", idx + 2));
        let action = ActionKind::parse(cols[0]).ok_or_else(bad)?;
        let rollback = RollbackCover::parse(cols[1]).ok_or_else(bad)?;
        let new_kind = match cols[4] {
            "-" => None,
            s => Some(ObjKind::parse(s).ok_or_else(bad)?),
        };
        let new_mode = u32::from_str_radix(cols[5], 8).map_err(|_| bad())?;
        let want_uid: u32 = cols[6].parse().map_err(|_| bad())?;
        let want_gid: u32 = cols[7].parse().map_err(|_| bad())?;
        let orig = match cols[9] {
            "-" => None,
            s => Some(Existing {
                kind: ObjKind::parse(s).ok_or_else(bad)?,
                mode: u32::from_str_radix(cols[10], 8).map_err(|_| bad())?,
                uid: cols[11].parse().map_err(|_| bad())?,
                gid: cols[12].parse().map_err(|_| bad())?,
                dev: cols[13].parse().map_err(|_| bad())?,
                ino: cols[14].parse().map_err(|_| bad())?,
                digest: cols[15].to_string(),
            }),
        };
        out.push(Mutation {
            action,
            rollback,
            rel: cols[2].to_string(),
            dest: cols[3].to_string(),
            new_kind,
            new_mode,
            want_uid,
            want_gid,
            new_digest: cols[8].to_string(),
            orig,
        });
    }
    Ok(out)
}

pub fn touches_units(paths: &[String]) -> bool {
    paths.iter().any(|p| {
        p.starts_with("etc/systemd/system/")
            || p.starts_with("lib/systemd/system/")
            || p.starts_with("usr/lib/systemd/system/")
    })
}

pub fn touches_udev(paths: &[String]) -> bool {
    paths
        .iter()
        .any(|p| p.starts_with("etc/udev/rules.d/") || p.starts_with("usr/lib/udev/rules.d/"))
}

pub fn touched_kmod_abis(paths: &[String]) -> BTreeSet<String> {
    let mut abis = BTreeSet::new();
    for p in paths {
        if let Some(rest) = p.strip_prefix("usr/lib/modules/") {
            if p.ends_with(".ko") || p.ends_with(".ko.xz") || p.ends_with(".ko.zst") {
                if let Some((abi, _)) = rest.split_once('/') {
                    abis.insert(abi.to_string());
                }
            }
        }
    }
    abis
}

fn decide_tracked(
    rel: &str,
    path: &Path,
    state: &DestState,
    old: Option<&Installed>,
    new_hash: &str,
) -> io::Result<Decision> {
    match state {
        DestState::Missing | DestState::Directory => Ok(Decision::Install),
        DestState::Present(_) => configs::decide(rel, path, old, new_hash),
    }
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
