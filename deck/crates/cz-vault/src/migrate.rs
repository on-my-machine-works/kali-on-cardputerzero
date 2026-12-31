//! Moves the files of `~/captures` into a new vault. Each copy is compared before the
//! original is overwritten.

use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;

use cz_os::signals;

use super::config::{owner, Env};
use super::error::{refused, Error, Result};
use super::mounts;
use super::sys::{self, Signature, Stat};
use super::MIB;
use cz_os::sha256::Sha256;

/// What was copied, by its folder and name, and how it looked then.
pub type Copied = HashMap<(u64, CString), Signature>;

fn shown(name: &CStr) -> std::borrow::Cow<'_, str> {
    name.to_string_lossy()
}

pub fn copy_data(from: RawFd, to: RawFd) -> Result<()> {
    let mut buf = vec![0; MIB as usize];
    loop {
        signals::check()?;
        match sys::read(from, &mut buf)? {
            0 => return Ok(()),
            n => sys::write_all(to, &buf[..n])?,
        }
    }
}

fn digest(fd: RawFd) -> Result<[u8; 32]> {
    sys::rewind(fd)?;
    let mut hash = Sha256::default();
    let mut buf = vec![0; MIB as usize];
    loop {
        signals::check()?;
        match sys::read(fd, &mut buf)? {
            0 => return Ok(hash.finalize()),
            n => hash.update(&buf[..n]),
        }
    }
}

/// `a.tar.gz` becomes `a-1.tar.gz`, or the next number that `taken` does not know.
pub fn free_name(name: &CStr, taken: &mut dyn FnMut(&CStr) -> Result<bool>) -> Result<CString> {
    let bytes = name.to_bytes();
    let dot = match bytes.first() {
        Some(b'.') => None,
        _ => bytes.iter().position(|b| *b == b'.'),
    };
    let (stem, rest) = bytes.split_at(dot.unwrap_or(bytes.len()));
    for i in 1..10000 {
        let candidate = [stem, format!("-{i}").as_bytes(), rest].concat();
        let candidate = sys::cstr(OsStr::from_bytes(&candidate))?;
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    refused(format!("too many copies of {}", shown(name)))
}

fn copy_attributes(from: &Stat, to: RawFd) -> Result<()> {
    sys::fchown(to, from.uid, from.gid)?;
    sys::fchmod(to, from.mode & 0o777)?;
    sys::set_times(to, from)
}

fn copy_file(name: &CStr, st: &Stat, src: RawFd, dst: RawFd) -> Result<()> {
    let from = sys::open_file_at(src, name)?;
    let from = from.as_raw_fd();
    if sys::fstat(from)?.signature() != st.signature() {
        return refused(format!("{} changed during migration", shown(name)));
    }
    let want = digest(from)?;
    let mut name = name.to_owned();
    if sys::exists_at(dst, &name)? {
        // A move that was cut short left a copy.
        let same = sys::open_file_at(dst, &name).and_then(|there| {
            let there = there.as_raw_fd();
            Ok(sys::fstat(there)?.is_file() && digest(there)? == want)
        });
        match same {
            Ok(true) => return Ok(()),
            Ok(false) | Err(Error::Os(_)) => {}
            Err(e) => return Err(e),
        }
        name = free_name(&name, &mut |other| sys::exists_at(dst, other))?;
    }
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC;
    let to = sys::open_at(dst, &name, flags, 0o600)?;
    let to = to.as_raw_fd();
    sys::rewind(from)?;
    copy_data(from, to)?;
    copy_attributes(st, to)?;
    sys::fsync(to)?;
    sys::drop_cache(to);
    if digest(to)? != want {
        return refused(format!("the copy of {} does not match", shown(&name)));
    }
    Ok(())
}

fn copy_link(name: &CStr, st: &Stat, src: RawFd, dst: RawFd) -> Result<()> {
    let to = sys::readlink_at(src, name)?;
    match sys::symlink_at(&to, dst, name) {
        Ok(()) => sys::chown_at(dst, name, st.uid, st.gid),
        Err(e) if e.errno() == Some(libc::EEXIST) => {
            if sys::readlink_at(dst, name)? != to {
                return refused(format!("conflicting link: {}", shown(name)));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub fn copy_in(env: &Env, src: RawFd, dst: RawFd, done: &mut Copied) -> Result<()> {
    let target = env.target();
    let target = target.display();
    let parent = sys::fstat(src)?;
    for name in sys::list(src)? {
        let st = sys::stat_at(src, &name)?;
        if st.dev != parent.dev {
            return refused(format!("unmount {} in {target} first", shown(&name)));
        }
        if st.is_dir() {
            sys::mkdir_if_missing(dst, &name, 0o700)?;
            let (here, there) = (sys::folder_at(src, &name)?, sys::folder_at(dst, &name)?);
            copy_in(env, here.as_raw_fd(), there.as_raw_fd(), done)?;
            copy_attributes(&st, there.as_raw_fd())?;
            continue;
        }
        let key = (parent.ino, name);
        if done.get(&key) == Some(&st.signature()) {
            continue;
        }
        let name = &key.1;
        if st.is_file() {
            copy_file(name, &st, src, dst)?;
        } else if st.is_link() {
            copy_link(name, &st, src, dst)?;
        } else {
            return refused(format!("{} in {target} is not a file", shown(name)));
        }
        done.insert(key, st.signature());
    }
    Ok(())
}

/// `false` when something that was not copied is left.
fn wipe(src: RawFd, done: &Copied) -> Result<bool> {
    let parent = sys::fstat(src)?;
    let mut empty = true;
    for name in sys::list(src)? {
        let st = sys::stat_at(src, &name)?;
        if st.dev != parent.dev {
            return refused(format!("unmount {} first", shown(&name)));
        }
        if st.is_dir() {
            let gone = wipe(sys::folder_at(src, &name)?.as_raw_fd(), done)?;
            if gone {
                sys::rmdir_at(src, &name)?;
            }
            empty &= gone;
            continue;
        }
        let key = (parent.ino, name);
        let name = &key.1;
        if done.get(&key) != Some(&st.signature()) {
            empty = false;
            continue;
        }
        if !st.is_file() || st.nlink > 1 {
            sys::unlink_at(src, name)?;
            continue;
        }
        let flags = libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let file = sys::open_at(src, name, flags, 0)?;
        let fd = file.as_raw_fd();
        if sys::fstat(fd)?.signature() != st.signature() {
            empty = false;
            continue;
        }
        sys::unlink_at(src, name)?;
        // It got another name meanwhile, which has to keep its data.
        if sys::fstat(fd)?.nlink > 0 {
            continue;
        }
        sys::overwrite(fd, st.size, |_| Ok(signals::check()?))?;
        sys::fsync(fd)?;
    }
    Ok(empty)
}

pub fn absorb(env: &Env, src: RawFd, vault: RawFd, done: &mut Copied) -> Result<()> {
    for _ in 0..3 {
        copy_in(env, src, vault, done)?;
        sys::syncfs(vault)?;
        if wipe(src, done)? {
            return sys::fsync(src);
        }
    }
    refused(format!(
        "files in {} keep changing. Close the programs that write there, then lock and open the vault",
        env.target().display()
    ))
}

pub fn size_of_tree(fd: RawFd) -> Result<u64> {
    let dev = sys::fstat(fd)?.dev;
    let mut total = 0;
    for name in sys::list(fd)? {
        let st = sys::stat_at(fd, &name)?;
        if st.dev != dev {
            return refused(format!("unmount {} first", shown(&name)));
        }
        if st.is_dir() {
            total += size_of_tree(sys::folder_at(fd, &name)?.as_raw_fd())?;
        }
        total += st.size.div_ceil(4096) * 4096;
    }
    Ok(total)
}

/// Net Map kept its history here before it used `~/captures`. Once moved, it goes into the
/// vault like every other file. Net Map joins two histories itself.
pub fn adopt_scans(env: &Env, under: RawFd) -> Result<()> {
    adopt_scans_unless(env, under, mounts::users_under)
}

fn adopt_scans_unless(
    env: &Env,
    under: RawFd,
    busy: impl FnOnce(&std::path::Path) -> std::collections::BTreeSet<String>,
) -> Result<()> {
    let home = env.home();
    let mut at: Vec<OwnedFd> = vec![sys::folder(&home)?];
    for name in [c".local", c"share", c"cz-deck"] {
        match sys::folder_at(at[at.len() - 1].as_raw_fd(), name) {
            Ok(fd) => at.push(fd),
            Err(_) => return Ok(()),
        }
    }
    let (share, old) = (at[2].as_raw_fd(), at[3].as_raw_fd());
    match sys::if_there(sys::stat_at(old, c"netmap.db"))? {
        Some(st) if st.is_file() => {}
        _ => return Ok(()),
    }
    let busy = busy(&home.join(".local/share/cz-deck"));
    if !busy.is_empty() {
        return refused(format!("close {} first", mounts::joined(busy)));
    }
    if sys::mkdir_if_missing(under, c"netmap", 0o755)? {
        let (uid, gid) = owner();
        sys::chown_at(under, c"netmap", uid, gid)?;
    }
    let new = sys::folder_at(under, c"netmap")?;
    let new = new.as_raw_fd();
    if sys::exists_at(new, c"netmap.db")? {
        return Ok(());
    }
    // The write-ahead log first: the database is not complete without it.
    for name in [c"netmap.db-wal", c"netmap.db"] {
        sys::if_there(sys::rename_at(old, name, new, name))?;
    }
    sys::if_there(sys::unlink_at(old, c"netmap.db-shm"))?;
    sys::fsync(new)?;
    sys::fsync(old)?;
    let _ = sys::rmdir_at(share, c"cz-deck");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::super::sys::{seam, Call};
    use super::super::testing::Temp;
    use super::*;

    struct Rig {
        temp: Temp,
        src: PathBuf,
        dst: PathBuf,
        fds: [OwnedFd; 2],
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let temp = Temp::new(name);
            let (src, dst) = (temp.dir("src"), temp.dir("dst"));
            let fds = [&src, &dst].map(|p| sys::folder(p).unwrap());
            Self {
                temp,
                src,
                dst,
                fds,
            }
        }

        fn absorb(&self, done: &mut Copied) -> Result<()> {
            absorb(
                &Env::default(),
                self.fds[0].as_raw_fd(),
                self.fds[1].as_raw_fd(),
                done,
            )
        }

        fn left(&self) -> usize {
            fs::read_dir(&self.src).unwrap().count()
        }
    }

    fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, at: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for path in fs::read_dir(at).unwrap().map(|e| e.unwrap().path()) {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string();
                if path.is_symlink() {
                    let to = fs::read_link(&path).unwrap();
                    out.insert(name, to.as_os_str().as_bytes().to_vec());
                } else if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.insert(name, fs::read(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn files(want: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
        want.iter()
            .map(|(n, d)| (n.to_string(), d.to_vec()))
            .collect()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn files_move_with_their_attributes() {
        let rig = Rig::new("move-files");
        let log = rig.src.join("notes/a.log");
        fs::create_dir_all(rig.src.join("notes/deep")).unwrap();
        fs::write(&log, "plain").unwrap();
        set_mode(&log, 0o640);
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000);
        fs::File::options()
            .write(true)
            .open(&log)
            .unwrap()
            .set_modified(time)
            .unwrap();
        fs::write(
            rig.src.join("notes/deep/big"),
            vec![3; 3 * MIB as usize + 17],
        )
        .unwrap();
        symlink("notes/a.log", rig.src.join("link")).unwrap();
        let before = tree(&rig.src);
        rig.absorb(&mut Copied::new()).unwrap();
        assert_eq!(tree(&rig.dst), before);
        let moved = rig.dst.join("notes/a.log");
        assert_eq!(
            (mode(&moved), fs::metadata(&moved).unwrap().mtime()),
            (0o640, 1000)
        );
        assert_eq!(rig.left(), 0);
    }

    #[test]
    fn empty_app_folders_move_and_keep_their_mode() {
        let rig = Rig::new("move-folders");
        for (name, mode) in [("cz-nfc", 0o700), ("photos/2026", 0o750), ("notes", 0o755)] {
            fs::create_dir_all(rig.src.join(name)).unwrap();
            set_mode(&rig.src.join(name), mode);
        }
        fs::create_dir(rig.dst.join("notes")).unwrap();
        fs::write(rig.dst.join("notes/a.log"), "kept").unwrap();
        rig.absorb(&mut Copied::new()).unwrap();
        assert_eq!(rig.left(), 0);
        let modes = ["cz-nfc", "photos/2026", "notes"].map(|n| mode(&rig.dst.join(n)));
        assert_eq!(modes, [0o700, 0o750, 0o755]);
        assert_eq!(tree(&rig.dst), files(&[("notes/a.log", b"kept")]));
    }

    #[test]
    fn a_bad_copy_keeps_the_original() {
        let rig = Rig::new("move-bad");
        fs::write(rig.src.join("a"), "plain").unwrap();
        // The disk changes a byte after the copy was written.
        let spoil = |call: &Call| {
            if let Call::Sync(fd) = call {
                // SAFETY: the test only borrows the descriptor.
                let mut file = std::mem::ManuallyDrop::new(unsafe { fs::File::from_raw_fd(*fd) });
                file.write_all(b"!").unwrap();
            }
            Ok(())
        };
        let done = seam::with(spoil, || rig.absorb(&mut Copied::new()));
        assert_eq!(
            done.unwrap_err().to_string(),
            "the copy of a does not match"
        );
        assert_eq!(fs::read(rig.src.join("a")).unwrap(), b"plain");
    }

    #[test]
    fn a_move_that_was_cut_short_goes_on_without_a_second_copy() {
        let rig = Rig::new("move-again");
        fs::write(rig.src.join("a"), "same").unwrap();
        fs::write(rig.dst.join("a"), "same").unwrap();
        rig.absorb(&mut Copied::new()).unwrap();
        assert_eq!(tree(&rig.dst), files(&[("a", b"same")]));
        assert_eq!(rig.left(), 0);
    }

    #[test]
    fn another_file_of_the_same_name_is_kept() {
        let rig = Rig::new("move-names");
        fs::write(rig.src.join("a.tar.gz"), "new").unwrap();
        fs::write(rig.dst.join("a.tar.gz"), "old").unwrap();
        rig.absorb(&mut Copied::new()).unwrap();
        assert_eq!(
            tree(&rig.dst),
            files(&[("a.tar.gz", b"old"), ("a-1.tar.gz", b"new")])
        );
    }

    #[test]
    fn a_free_name_keeps_the_extension() {
        for (name, taken, want) in [
            ("hs_1.pcapng", 0, "hs_1-1.pcapng"),
            ("a.tar.gz", 2, "a-3.tar.gz"),
            ("README", 0, "README-1"),
            (".hidden.log", 0, ".hidden.log-1"),
        ] {
            let mut left = taken;
            let mut is_taken = |_: &CStr| {
                left -= 1;
                Ok(left >= 0)
            };
            let got = free_name(&CString::new(name).unwrap(), &mut is_taken).unwrap();
            assert_eq!(got.to_str().unwrap(), want);
        }
        let all = free_name(c"a", &mut |_| Ok(true)).unwrap_err();
        assert_eq!(all.to_string(), "too many copies of a");
    }

    #[test]
    fn a_file_that_changed_after_its_copy_is_copied_again() {
        let rig = Rig::new("move-changed");
        fs::write(rig.src.join("a"), "first").unwrap();
        let mut done = Copied::new();
        let [src, dst] = [&rig.fds[0], &rig.fds[1]].map(|fd| fd.as_raw_fd());
        copy_in(&Env::default(), src, dst, &mut done).unwrap();
        fs::write(rig.src.join("a"), "second").unwrap();
        assert!(!wipe(src, &done).unwrap());
        assert_eq!(fs::read(rig.src.join("a")).unwrap(), b"second");
        rig.absorb(&mut done).unwrap();
        assert_eq!(
            tree(&rig.dst),
            files(&[("a", b"first"), ("a-1", b"second")])
        );
    }

    #[test]
    fn the_plaintext_is_overwritten_but_not_through_another_name() {
        let rig = Rig::new("move-wipe");
        fs::write(rig.src.join("a"), "plain").unwrap();
        fs::write(rig.src.join("b"), "kept").unwrap();
        let elsewhere = rig.temp.path("elsewhere");
        fs::hard_link(rig.src.join("b"), &elsewhere).unwrap();
        let mut held = fs::File::open(rig.src.join("a")).unwrap();
        rig.absorb(&mut Copied::new()).unwrap();
        let mut now = Vec::new();
        held.read_to_end(&mut now).unwrap();
        assert_eq!(now, [0; 5]);
        assert_eq!(fs::read(&elsewhere).unwrap(), b"kept");
        assert_eq!(rig.left(), 0);
    }

    #[test]
    fn both_names_of_a_file_are_kept() {
        let rig = Rig::new("move-hard");
        fs::write(rig.src.join("one"), "data").unwrap();
        fs::hard_link(rig.src.join("one"), rig.src.join("two")).unwrap();
        rig.absorb(&mut Copied::new()).unwrap();
        assert_eq!(tree(&rig.dst), files(&[("one", b"data"), ("two", b"data")]));
    }

    #[test]
    fn links_are_moved_and_never_followed() {
        let rig = Rig::new("move-links");
        let outside = rig.temp.dir("outside");
        fs::write(outside.join("file"), "not ours").unwrap();
        symlink(&outside, rig.src.join("link")).unwrap();
        rig.absorb(&mut Copied::new()).unwrap();
        assert_eq!(fs::read(outside.join("file")).unwrap(), b"not ours");
        assert_eq!(fs::read_link(rig.dst.join("link")).unwrap(), outside);
        assert!(sys::folder(&rig.dst.join("link")).is_err());

        symlink("one", rig.src.join("other")).unwrap();
        symlink("two", rig.dst.join("other")).unwrap();
        let why = rig.absorb(&mut Copied::new()).unwrap_err();
        assert_eq!(why.to_string(), "conflicting link: other");
        for (root, to) in [(&rig.src, "one"), (&rig.dst, "two")] {
            assert_eq!(fs::read_link(root.join("other")).unwrap(), Path::new(to));
        }
    }

    struct Scans {
        temp: Temp,
        old: PathBuf,
        new: PathBuf,
    }

    impl Scans {
        fn new(name: &str) -> Self {
            let temp = Temp::new(name);
            let old = temp.dir(".local/share/cz-deck");
            temp.dir("captures");
            for name in ["netmap.db", "netmap.db-wal", "netmap.db-shm"] {
                fs::write(old.join(name), name).unwrap();
            }
            let new = temp.path("captures/netmap");
            Self { temp, old, new }
        }

        fn adopt(&self, busy: &[&str]) -> Result<()> {
            let env = Env::with(&[("CZ_VAULT_HOME", &self.temp.path(""))]);
            let under = sys::folder(&self.temp.path("captures")).unwrap();
            let busy: BTreeSet<_> = busy.iter().map(|s| s.to_string()).collect();
            adopt_scans_unless(&env, under.as_raw_fd(), |_| busy)
        }
    }

    const WHOLE: [(&str, &[u8]); 2] = [
        ("netmap.db", b"netmap.db"),
        ("netmap.db-wal", b"netmap.db-wal"),
    ];

    #[test]
    fn the_net_map_history_goes_into_captures_with_its_log() {
        let rig = Scans::new("scans-move");
        rig.adopt(&[]).unwrap();
        assert_eq!(tree(&rig.new), files(&WHOLE));
        assert!(!rig.old.exists());
        rig.adopt(&[]).unwrap();
    }

    #[test]
    fn a_history_that_moved_by_half_goes_on() {
        let rig = Scans::new("scans-half");
        fs::create_dir(&rig.new).unwrap();
        fs::rename(rig.old.join("netmap.db-wal"), rig.new.join("netmap.db-wal")).unwrap();
        rig.adopt(&[]).unwrap();
        assert_eq!(tree(&rig.new), files(&WHOLE));
    }

    #[test]
    fn a_history_replaces_none_and_follows_no_link() {
        let rig = Scans::new("scans-keep");
        fs::create_dir(&rig.new).unwrap();
        fs::write(rig.new.join("netmap.db"), "newer").unwrap();
        rig.adopt(&[]).unwrap();
        assert_eq!(fs::read(rig.new.join("netmap.db")).unwrap(), b"newer");
        assert_eq!(tree(&rig.old).len(), 3);
        fs::remove_file(rig.new.join("netmap.db")).unwrap();
        let away = rig.temp.path("away");
        fs::rename(&rig.old, &away).unwrap();
        symlink(&away, &rig.old).unwrap();
        rig.adopt(&[]).unwrap();
        assert_eq!(tree(&away).len(), 3);
    }

    #[test]
    fn a_history_does_not_move_under_an_open_net_map() {
        let rig = Scans::new("scans-busy");
        let why = rig.adopt(&["cz-netmap"]).unwrap_err();
        assert_eq!(why.to_string(), "close cz-netmap first");
        assert_eq!(tree(&rig.old).len(), 3);
    }
}
