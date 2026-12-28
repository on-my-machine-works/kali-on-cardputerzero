//! Moves the captures that waited in RAM into the open vault. Each file is safe there before
//! it leaves the RAM.

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, OsStr};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cz_os::signals;

use super::config::{owner, Env, RAM_CAPTURES};
use super::error::{refused, Error, Result};
use super::migrate::{copy_data, free_name};
use super::mounts;
use super::sys::{self, Stat};
use super::MIB;

/// Less than the time that another command waits for this one (see `exclusive`).
const TIME: Duration = Duration::from_secs(4);
const MAX_DEPTH: usize = 32;

const IN_USE: &str = "in use";
const ODD: &str = "not a plain file";
const FULL: &str = "the vault is full";
const LATE: &str = "out of time";
const FAILED: &str = "could not be copied";
const STOPPED: &str = "stopped";

fn ram_folder(env: &Env) -> Option<OwnedFd> {
    let parent = sys::folder(&env.runtime_dir()?).ok()?;
    sys::folder_at(parent.as_raw_fd(), RAM_CAPTURES).ok()
}

fn count_files(src: RawFd, depth: usize) -> Result<usize> {
    let dev = sys::fstat(src)?.dev;
    let mut count = 0;
    for name in sys::list(src)? {
        count += (|| {
            let st = sys::stat_at(src, &name)?;
            if st.is_dir() && st.dev == dev && depth < MAX_DEPTH {
                return count_files(sys::folder_at(src, &name)?.as_raw_fd(), depth + 1);
            }
            Ok(usize::from(st.is_file()))
        })()
        .unwrap_or(0);
    }
    Ok(count)
}

pub fn ram_captures(env: &Env) -> usize {
    ram_folder(env).map_or(0, |loot| count_files(loot.as_raw_fd(), 0).unwrap_or(0))
}

/// How many files moved since the vault was locked the last time.
pub fn adopted_captures(env: &Env) -> usize {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let read = || {
        let file = sys::open(&env.adopted(), flags, 0).ok()?;
        let mut buf = [0; 16];
        let n = sys::read(file.as_raw_fd(), &mut buf).ok()?;
        std::str::from_utf8(&buf[..n]).ok()?.trim().parse().ok()
    };
    read().unwrap_or(0)
}

fn remember_adopted(env: &Env, count: usize) {
    let total = adopted_captures(env) + count;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW;
    let _ = sys::open(&env.adopted(), flags, 0o644)
        .and_then(|file| sys::write_all(file.as_raw_fd(), format!("{total}\n").as_bytes()));
}

pub fn forget_adopted(env: &Env) {
    let _ = sys::unlink_if_there(&env.adopted());
}

/// `.card.json.tmp.123` of a program 123 that still runs. An app renames this file to its real
/// name in a moment (`atomic_write_private`).
fn is_unfinished(name: &CStr) -> bool {
    let name = name.to_bytes();
    let Some(dot) = name.iter().rposition(|b| *b == b'.') else {
        return false;
    };
    let pid = &name[dot + 1..];
    let real = name[..dot]
        .strip_prefix(b".")
        .and_then(|n| n.strip_suffix(b".tmp"));
    real.is_some_and(|n| !n.is_empty())
        && !pid.is_empty()
        && pid.iter().all(u8::is_ascii_digit)
        && Path::new("/proc").join(OsStr::from_bytes(pid)).exists()
}

type Into<'a> = &'a mut dyn FnMut() -> Result<RawFd>;

struct Adoption {
    vault_dev: u64,
    home: PathBuf,
    in_use: BTreeSet<u64>,
    uid: u32,
    until: Instant,
    moved: usize,
    left: Vec<(&'static str, usize)>,
    stopped: bool,
}

impl Adoption {
    fn new(env: &Env, vault: RawFd, loot: RawFd, time: Duration) -> Result<Self> {
        Ok(Self {
            vault_dev: sys::fstat(vault)?.dev,
            home: env.home(),
            in_use: mounts::files_in_use(loot),
            uid: 0,
            until: Instant::now() + time,
            moved: 0,
            left: Vec::new(),
            stopped: false,
        })
    }

    fn run(&mut self, loot: RawFd, vault: RawFd) -> Result<()> {
        // A program that opens a file for writing breaks our lease on it. The kernel then sends
        // SIGIO, which ends a program by default.
        // SAFETY: plain values.
        unsafe { libc::signal(libc::SIGIO, libc::SIG_IGN) };
        let _owner = sys::ActAs::user(owner())?;
        self.uid = sys::effective_ids().0;
        let vault_dev = self.vault_dev;
        self.tree(loot, &mut || Ok(vault), vault_dev, 0)
    }

    fn leave(&mut self, why: &'static str) {
        match self.left.iter_mut().find(|(reason, _)| *reason == why) {
            Some((_, n)) => *n += 1,
            None => self.left.push((why, 1)),
        }
    }

    /// `into` makes the folder in the vault. The first file asks for it, so that an empty
    /// folder is not copied. Staged `ir/` files adopt into `~/ir/` instead of `~/captures/`.
    fn tree(&mut self, src: RawFd, into: Into, dst_dev: u64, depth: usize) -> Result<()> {
        let dev = sys::fstat(src)?.dev;
        for name in sys::list(src)? {
            let done = (|| {
                let st = sys::stat_at(src, &name)?;
                if st.is_dir() && st.dev == dev && depth < MAX_DEPTH {
                    let here = sys::folder_at(src, &name)?;
                    let ir_home = (depth == 0 && name.as_c_str() == c"ir").then(|| self.home.clone());
                    let next_dev = match &ir_home {
                        Some(h) => sys::lstat(h)?.dev,
                        None => dst_dev,
                    };
                    let mut made: Option<OwnedFd> = None;
                    let mut make = || {
                        if made.is_none() {
                            let fd = match &ir_home {
                                Some(h) => {
                                    let base = sys::folder(h)?;
                                    let fd = subfolder(next_dev, &name, base.as_raw_fd())?;
                                    sys::fchmod(fd.as_raw_fd(), 0o700)?;
                                    fd
                                }
                                None => subfolder(next_dev, &name, into()?)?,
                            };
                            made = Some(fd);
                        }
                        Ok(made.as_ref().map_or(-1, |fd| fd.as_raw_fd()))
                    };
                    self.tree(here.as_raw_fd(), &mut make, next_dev, depth + 1)?;
                    return Ok(None);
                }
                self.file(&name, &st, src, into).map(Some)
            })();
            match done {
                Ok(None) => {}
                Ok(Some(None)) => self.moved += 1,
                Ok(Some(Some(why))) => self.leave(why),
                Err(Error::Stopped) => {
                    self.stopped = true;
                    self.leave(STOPPED);
                }
                Err(e) if e.is_missing() && !sys::list(src)?.contains(&name) => {}
                Err(e) if matches!(e.errno(), Some(libc::ENOSPC | libc::EDQUOT)) => {
                    self.leave(FULL);
                }
                Err(_) => self.leave(FAILED),
            }
        }
        Ok(())
    }

    /// Why the file stays in RAM, or `None` if it moved.
    fn file(
        &mut self,
        name: &CStr,
        st: &Stat,
        src: RawFd,
        into: Into,
    ) -> Result<Option<&'static str>> {
        if self.stopped {
            return Ok(Some(STOPPED));
        }
        if Instant::now() >= self.until {
            return Ok(Some(LATE));
        }
        let plain = st.is_file() && st.nlink == 1 && st.uid == self.uid;
        if !plain || st.dev != sys::fstat(src)?.dev {
            return Ok(Some(ODD));
        }
        if is_unfinished(name) || self.in_use.contains(&st.ino) {
            return Ok(Some(IN_USE));
        }
        let file = sys::open_file_at(src, name)?;
        let fd = file.as_raw_fd();
        if !sys::lease(fd) {
            return Ok(Some(IN_USE));
        }
        let unchanged = || -> Result<bool> {
            let (open, named) = (sys::fstat(fd)?, sys::stat_at(src, name)?);
            Ok(open.signature() == st.signature()
                && named.signature() == st.signature()
                && sys::lease_holds(fd))
        };
        if !unchanged()? {
            return Ok(Some(IN_USE));
        }
        let into = into()?;
        if st.size + MIB > sys::space_of(into)?.free {
            return Ok(Some(FULL));
        }
        // It has no name until it is complete, so a power cut leaves no half file.
        let flags = libc::O_TMPFILE | libc::O_RDWR | libc::O_CLOEXEC;
        let copy = sys::open_at(into, c".", flags, 0o600)?;
        copy_data(fd, copy.as_raw_fd())?;
        sys::set_times(copy.as_raw_fd(), st)?;
        sys::fsync(copy.as_raw_fd())?;
        sys::drop_cache(copy.as_raw_fd());
        if sys::fstat(copy.as_raw_fd())?.size != st.size || !unchanged()? {
            return Ok(Some(IN_USE));
        }
        let mut taken = |other: &CStr| match sys::name_file(copy.as_raw_fd(), into, other) {
            Ok(()) => Ok(false),
            Err(e) if e.errno() == Some(libc::EEXIST) => Ok(true),
            Err(e) => Err(e),
        };
        if taken(name)? {
            free_name(name, &mut taken)?;
        }
        sys::fsync(into)?;
        if !unchanged()? {
            return Ok(Some(IN_USE));
        }
        sys::unlink_at(src, name)?;
        Ok(None)
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match self.moved {
            0 => {}
            1 => lines.push("Moved 1 RAM capture into ~/captures.".into()),
            n => lines.push(format!("Moved {n} RAM captures into ~/captures.")),
        }
        let total = self.left.iter().map(|(_, n)| n).sum();
        match self.left.as_slice() {
            [] => {}
            [(why, _)] => lines.push(left(total, why)),
            many => {
                let why = mounts::joined(many.iter().map(|(why, n)| format!("{n} {why}")));
                lines.push(left(total, &why));
            }
        }
        lines
    }
}

fn left(count: usize, why: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("Left {count} file{s} in RAM: {why}.")
}

fn subfolder(dev: u64, name: &CString, at: RawFd) -> Result<OwnedFd> {
    if sys::mkdir_if_missing(at, name, 0o700)? {
        sys::fsync(at)?;
    }
    let fd = sys::folder_at(at, name)?;
    if sys::fstat(fd.as_raw_fd())?.dev != dev {
        return Err(std::io::Error::from_raw_os_error(libc::EXDEV).into());
    }
    Ok(fd)
}

fn vault_root(env: &Env) -> Result<OwnedFd> {
    if !sys::is_root() && env.userland() {
        return mounts::open_captures(env);
    }
    root_of(env, mounts::mapping())
}

fn root_of(env: &Env, dev: Option<mounts::Dev>) -> Result<OwnedFd> {
    let target = env.target();
    if let Some(dev) = dev {
        if mounts::mounts_of(Some(dev))?.contains(&target) {
            let vault = sys::folder(&target)?;
            if sys::fstat(vault.as_raw_fd())?.dev == dev.number() {
                return Ok(vault);
            }
        }
    }
    refused("open the vault first")
}

/// What it did, for the user. The files that it cannot move stay in RAM.
pub fn adopt(env: &Env) -> Result<Vec<String>> {
    adopt_within(env, TIME)
}

fn adopt_within(env: &Env, time: Duration) -> Result<Vec<String>> {
    let vault = vault_root(env)?;
    let Some(loot) = ram_folder(env) else {
        return Ok(Vec::new());
    };
    if sys::list(loot.as_raw_fd())?.is_empty() {
        return Ok(Vec::new());
    }
    let mut adoption = Adoption::new(env, vault.as_raw_fd(), loot.as_raw_fd(), time)?;
    let done = adoption.run(loot.as_raw_fd(), vault.as_raw_fd());
    if adoption.moved > 0 {
        remember_adopted(env, adoption.moved);
    }
    done?;
    Ok(adoption.lines())
}

/// The vault is open whatever happens here.
pub fn adopt_after_open(env: &Env) -> Vec<String> {
    told(
        env,
        signals::check()
            .map_err(Error::from)
            .and_then(|()| adopt(env)),
    )
}

fn told(env: &Env, done: Result<Vec<String>>) -> Vec<String> {
    done.unwrap_or_else(|e| {
        let why = if e == Error::Stopped { STOPPED } else { FAILED };
        match ram_captures(env) {
            0 => Vec::new(),
            count => vec![left(count, why)],
        }
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::super::sys::{seam, Call};
    use super::super::testing::Temp;
    use super::*;

    struct Rig {
        temp: Temp,
        env: Env,
        captures: PathBuf,
        ram: PathBuf,
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let temp = Temp::new(name);
            let captures = temp.dir("home/captures");
            let runtime = temp.dir("runtime");
            let env = Env::with(&[
                ("CZ_VAULT_HOME", &temp.path("home")),
                ("CZ_VAULT_TMP", &temp.dir("tmp")),
                ("CZ_VAULT_RUNTIME_DIR", &runtime),
            ]);
            temp.dir("home/.cz-vault");
            Self {
                ram: runtime.join("cz-loot"),
                temp,
                env,
                captures,
            }
        }

        fn ram(&self, path: &str, data: &[u8]) -> PathBuf {
            let file = self.ram.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, data).unwrap();
            file
        }

        fn adopt(&self) -> Vec<String> {
            adopt(&self.env).unwrap()
        }

        fn names(&self, folder: &str) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.captures.join(folder))
                .into_iter()
                .flatten()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    const ONE: &str = "Moved 1 RAM capture into ~/captures.";

    #[test]
    fn files_move_with_their_time_and_become_private() {
        let rig = Rig::new("adopt-move");
        let big = vec![7u8; 3 * MIB as usize + 7];
        for (path, data) in [
            ("nfc/card.json", &b"uid"[..]),
            ("w/hs.pcapng", &big),
            ("s/a/b/r", b""),
        ] {
            let file = rig.ram(path, data);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        fs::create_dir_all(rig.ram.join("empty")).unwrap();
        assert_eq!((ram_captures(&rig.env), adopted_captures(&rig.env)), (3, 0));
        assert_eq!(rig.adopt(), ["Moved 3 RAM captures into ~/captures."]);
        assert_eq!((ram_captures(&rig.env), adopted_captures(&rig.env)), (0, 3));
        assert_eq!(fs::read(rig.captures.join("w/hs.pcapng")).unwrap(), big);
        let (uid, gid) = sys::effective_ids();
        for path in ["nfc/card.json", "w/hs.pcapng", "s/a/b/r"] {
            let st = fs::metadata(rig.captures.join(path)).unwrap();
            assert_eq!(
                (st.mode() & 0o7777, st.uid(), st.gid()),
                (0o600, uid, gid),
                "{path}"
            );
            assert_eq!((st.mtime(), st.nlink()), (1_700_000_000, 1), "{path}");
            let folder = fs::metadata(rig.captures.join(path).parent().unwrap()).unwrap();
            assert_eq!(folder.mode() & 0o7777, 0o700);
        }
        assert!(!rig.captures.join("empty").exists());
        forget_adopted(&rig.env);
        assert_eq!(adopted_captures(&rig.env), 0);
        assert!(rig.adopt().is_empty());
    }

    #[test]
    fn a_taken_name_gets_a_number_and_replaces_nothing() {
        let rig = Rig::new("adopt-names");
        for i in 0..3u8 {
            rig.ram("w/hs_1.pcapng", &[i]);
            assert_eq!(rig.adopt(), [ONE]);
        }
        assert_eq!(
            rig.names("w"),
            ["hs_1-1.pcapng", "hs_1-2.pcapng", "hs_1.pcapng"]
        );
        for (name, data) in [("hs_1", 0), ("hs_1-1", 1), ("hs_1-2", 2)] {
            assert_eq!(
                fs::read(rig.captures.join(format!("w/{name}.pcapng"))).unwrap(),
                [data]
            );
        }
    }

    #[test]
    fn links_and_odd_files_stay_in_ram() {
        let rig = Rig::new("adopt-odd");
        let secret = rig.temp.dir("secret");
        fs::write(secret.join("key"), b"not a capture").unwrap();
        rig.ram("nfc/card.json", b"uid");
        symlink(secret.join("key"), rig.ram.join("nfc/link")).unwrap();
        symlink(&secret, rig.ram.join("linked")).unwrap();
        let fifo = sys::cstr(rig.ram.join("nfc/fifo")).unwrap();
        // SAFETY: `fifo` ends with NUL.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        fs::hard_link(rig.ram("nfc/twice", b"x"), rig.ram.join("nfc/twice-2")).unwrap();
        assert_eq!(rig.adopt(), [ONE, "Left 5 files in RAM: not a plain file."]);
        assert_eq!(rig.names(""), ["nfc"]);
        assert_eq!(rig.names("nfc"), ["card.json"]);
        assert_eq!(fs::read(secret.join("key")).unwrap(), b"not a capture");
    }

    #[test]
    fn a_link_on_either_side_is_not_followed() {
        let rig = Rig::new("adopt-link");
        let outside = rig.temp.dir("outside");
        symlink(&outside, rig.captures.join("nfc")).unwrap();
        let kept = rig.ram("nfc/card.json", b"uid");
        assert_eq!(rig.adopt(), ["Left 1 file in RAM: could not be copied."]);
        assert!(kept.exists());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        fs::remove_dir_all(&rig.ram).unwrap();
        fs::write(outside.join("file"), b"x").unwrap();
        symlink(&outside, &rig.ram).unwrap();
        assert!(rig.adopt().is_empty());
        assert_eq!(ram_captures(&rig.env), 0);
        assert!(outside.join("file").exists());
    }

    #[test]
    fn a_file_that_a_program_writes_stays() {
        let rig = Rig::new("adopt-busy");
        let busy = rig.ram("w/hs_2.pcapng", b"frame");
        let half = rig.ram(&format!("nfc/.card.json.tmp.{}", std::process::id()), b"{");
        rig.ram("w/hs_1.pcapng", b"frame");
        let mut writer = fs::File::options().append(true).open(&busy).unwrap();
        assert_eq!(rig.adopt(), [ONE, "Left 2 files in RAM: in use."]);
        writer.write_all(b" and more").unwrap();
        drop(writer);
        fs::remove_file(half).unwrap();
        assert_eq!(rig.adopt(), [ONE]);
        assert_eq!(
            fs::read(rig.captures.join("w/hs_2.pcapng")).unwrap(),
            b"frame and more"
        );
    }

    #[test]
    fn the_lease_alone_finds_a_writer_that_came_after_the_look_at_proc() {
        let rig = Rig::new("adopt-lease");
        let busy = rig.ram("w/late.pcapng", b"frame");
        let vault = sys::folder(&rig.captures).unwrap();
        let loot = sys::folder(&rig.ram).unwrap();
        let mut adoption = Adoption::new(&rig.env, vault.as_raw_fd(), loot.as_raw_fd(), TIME).unwrap();
        assert!(adoption.in_use.is_empty());
        let _writer = fs::File::options().append(true).open(&busy).unwrap();
        adoption.run(loot.as_raw_fd(), vault.as_raw_fd()).unwrap();
        assert_eq!(adoption.lines(), ["Left 1 file in RAM: in use."]);
    }

    #[test]
    fn a_file_that_a_program_locked_for_reading_stays() {
        let rig = Rig::new("adopt-locked");
        let held = fs::File::open(rig.ram("w/index", b"x")).unwrap();
        rig.ram("w/free", b"x");
        // SAFETY: an open descriptor.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        assert_eq!(rig.adopt(), [ONE, "Left 1 file in RAM: in use."]);
        drop(held);
        assert_eq!(rig.adopt(), [ONE]);
    }

    #[test]
    fn a_file_that_changes_during_the_copy_stays() {
        let rig = Rig::new("adopt-change");
        let kept = rig.ram("nfc/log.csv", b"a,b");
        let path = kept.clone();
        let write = move |call: &Call| {
            if matches!(call, Call::Sync(_)) {
                // Without O_NONBLOCK this would wait for the lease.
                let flags = libc::O_NONBLOCK;
                let _ = fs::File::options()
                    .write(true)
                    .custom_flags(flags)
                    .open(&path);
            }
            Ok(())
        };
        let lines = seam::with(write, || rig.adopt());
        assert_eq!(lines, ["Left 1 file in RAM: in use."]);
        assert!(kept.exists());
        assert!(rig.names("nfc").is_empty());
    }

    #[test]
    fn a_copy_is_on_disk_before_its_source_goes() {
        let rig = Rig::new("adopt-order");
        let kept = rig.ram("nfc/card.json", b"uid");
        let steps = Rc::new(RefCell::new(Vec::new()));
        let (seen, source) = (steps.clone(), kept.clone());
        let watch = move |call: &Call| {
            match call {
                Call::Sync(fd) => {
                    let at = fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
                    seen.borrow_mut().push(format!("sync {}", at.display()));
                }
                Call::Unlink(name) => {
                    assert!(source.exists());
                    seen.borrow_mut()
                        .push(format!("unlink {}", name.to_string_lossy()));
                }
                _ => {}
            }
            Ok(())
        };
        assert_eq!(seam::with(watch, || rig.adopt()), [ONE]);
        assert!(!kept.exists());
        let steps = steps.borrow();
        let nfc = format!("sync {}/nfc", rig.captures.display());
        assert_eq!(
            steps[0],
            format!("sync {}", rig.captures.display()),
            "the new folder"
        );
        assert!(
            steps[1].starts_with(&nfc) && steps[1] != nfc,
            "the file: {steps:?}"
        );
        assert_eq!(steps[2..4], [nfc, "unlink card.json".into()]);
    }

    #[test]
    fn an_error_a_full_vault_and_a_stop_keep_the_source() {
        let failing = |errno: i32| Err(std::io::Error::from_raw_os_error(errno).into());
        type Hook = Box<dyn FnMut(&Call) -> Result<()>>;
        let cases: [(&str, Hook); 3] = [
            (
                "could not be copied",
                Box::new(move |c| {
                    if matches!(c, Call::SetTimes) {
                        failing(libc::EIO)
                    } else {
                        Ok(())
                    }
                }),
            ),
            (
                "the vault is full",
                Box::new(move |c| {
                    if matches!(c, Call::Space) {
                        failing(libc::ENOSPC)
                    } else {
                        Ok(())
                    }
                }),
            ),
            (
                "stopped",
                Box::new(|c| {
                    if matches!(c, Call::SetTimes) {
                        Err(Error::Stopped)
                    } else {
                        Ok(())
                    }
                }),
            ),
        ];
        for (why, hook) in cases {
            let rig = Rig::new("adopt-fail");
            let files = [rig.ram("x/0", b"a"), rig.ram("x/1", b"b")];
            assert_eq!(
                seam::with(hook, || rig.adopt()),
                [format!("Left 2 files in RAM: {why}.")]
            );
            assert!(files.iter().all(|f| f.exists()), "{why}");
            assert!(rig.names("x").is_empty(), "{why}");
            assert_eq!(adopted_captures(&rig.env), 0);
        }
        let rig = Rig::new("adopt-late");
        let file = rig.ram("x/0", b"a");
        let lines = adopt_within(&rig.env, Duration::ZERO).unwrap();
        assert_eq!(lines, ["Left 1 file in RAM: out of time."]);
        assert!(file.exists());
    }

    #[test]
    fn different_reasons_are_counted_one_by_one() {
        let rig = Rig::new("adopt-reasons");
        symlink("/etc/passwd", rig.ram("a/x", b"x").with_file_name("link")).unwrap();
        let busy = rig.ram("a/busy", b"x");
        let _writer = fs::File::options().append(true).open(busy).unwrap();
        assert_eq!(
            rig.adopt(),
            [ONE, "Left 2 files in RAM: 1 in use, 1 not a plain file."]
        );
    }

    #[test]
    fn a_failed_move_does_not_fail_the_unlock() {
        let rig = Rig::new("adopt-told");
        assert!(told(&rig.env, refused("x")).is_empty());
        rig.ram("nfc/card.json", b"uid");
        assert_eq!(
            told(&rig.env, refused("x")),
            ["Left 1 file in RAM: could not be copied."]
        );
        assert_eq!(
            told(&rig.env, Err(Error::Stopped)),
            ["Left 1 file in RAM: stopped."]
        );
    }

    #[test]
    fn moving_needs_an_open_vault() {
        let why = root_of(&Env::default(), None).unwrap_err();
        assert_eq!(why, Error::Refused("open the vault first".into()));
    }

    #[test]
    fn only_a_half_written_file_of_a_running_program_is_unfinished() {
        let me = std::process::id();
        for (name, want) in [
            (format!(".card.json.tmp.{me}"), true),
            (format!(".a.tmp.b.tmp.{me}"), true),
            (format!("card.json.tmp.{me}"), false),
            (format!("..tmp.{me}"), false),
            (format!(".tmp.{me}"), false),
            (".card.json.tmp.4194305".into(), false),
            (".card.json.tmp.".into(), false),
            (".card.json.tmp.1x".into(), false),
            (".hidden".into(), false),
        ] {
            assert_eq!(
                is_unfinished(&CString::new(name.clone()).unwrap()),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn adopts_radio_bt_and_ir_without_clobbering_or_following_links() {
        let rig = Rig::new("adopt-ir-rf");
        let home_ir = rig.temp.dir("home/ir");
        fs::set_permissions(&home_ir, fs::Permissions::from_mode(0o755)).unwrap();
        let existing = home_ir.join("learned.ir");
        fs::write(&existing, b"existing-ir").unwrap();

        rig.ram("ir/learned.ir", b"staged-ir");
        rig.ram("cz-radio/ism_433.jsonl", b"{\"ok\":1}\n");
        rig.ram("cz-bt/bt_devices_1.txt", b"MAC\n");
        assert_eq!(rig.adopt(), ["Moved 3 RAM captures into ~/captures."]);

        assert_eq!(fs::read(&existing).unwrap(), b"existing-ir");
        let adopted_ir = home_ir.join("learned-1.ir");
        assert_eq!(fs::read(&adopted_ir).unwrap(), b"staged-ir");
        assert_eq!(fs::metadata(&home_ir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&adopted_ir).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(rig.captures.join("cz-radio/ism_433.jsonl")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(rig.captures.join("cz-bt/bt_devices_1.txt")).unwrap().mode() & 0o777,
            0o600
        );

        let outside = rig.temp.dir("outside-ir");
        fs::remove_dir_all(&home_ir).unwrap();
        symlink(&outside, &home_ir).unwrap();
        let kept = rig.ram("ir/learned.ir", b"blocked");
        assert_eq!(rig.adopt(), ["Left 1 file in RAM: could not be copied."]);
        assert!(kept.exists());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }
}
