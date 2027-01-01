//! The device mapping and its mounts: attach, mount, unmount, and close under time pressure.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cz_os::{signals, strerror};

use super::adopt;
use super::config::{self, Container, Env};
use super::error::{on, refused, Error, Result};
use super::process;
use super::secret::Secret;
use super::sys;
use super::MIB;

pub const NAME: &str = "cz_vault";
pub const MAPPER: &str = "/dev/mapper/cz_vault";
const MAPPER_C: &std::ffi::CStr = c"/dev/mapper/cz_vault";
pub const STAGE: &str = "/run/cz-vault/mnt";
/// Leaves time for the root remount within the 8 s switch hold-up.
const DIRTY_LIMIT: u64 = 8 * MIB;

const TERM_WAIT: Duration = Duration::from_millis(650);
const KILL_WAIT: Duration = Duration::from_millis(350);
const CLOSE_WAIT: Duration = Duration::from_millis(1250);
const WIPE_TERM_WAIT: Duration = Duration::from_millis(200);
const WIPE_KILL_WAIT: Duration = Duration::from_millis(150);
const WIPE_CLOSE_WAIT: Duration = Duration::from_millis(600);
const RETRY: Duration = Duration::from_millis(50);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Dev {
    major: u32,
    minor: u32,
}

impl Dev {
    fn parse(text: &str) -> Option<Self> {
        let (major, minor) = text.trim().split_once(':')?;
        Some(Self {
            major: major.parse().ok()?,
            minor: minor.parse().ok()?,
        })
    }

    // The return type of `makedev` differs between C libraries.
    #[allow(clippy::unnecessary_cast)]
    pub fn number(self) -> u64 {
        libc::makedev(self.major, self.minor) as u64
    }

    /// As in `/proc/<pid>/maps`.
    fn in_maps(self) -> String {
        format!("{:02x}:{:02x}", self.major, self.minor)
    }
}

pub fn mapping() -> Option<Dev> {
    fs::read_dir("/sys/class/block")
        .ok()?
        .flatten()
        .find_map(|entry| {
            if !entry.file_name().as_bytes().starts_with(b"dm-") {
                return None;
            }
            let name = fs::read_to_string(entry.path().join("dm/name")).ok()?;
            if name.trim() != NAME {
                return None;
            }
            Dev::parse(&fs::read_to_string(entry.path().join("dev")).ok()?)
        })
}

/// `mountinfo` writes a space, a tab, a line end and a backslash in a path as `\040` and so on.
fn unescape(field: &[u8]) -> OsString {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((byte, tail)) = rest.split_first() {
        let code = match (byte, tail) {
            (b'\\', [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', ..]) => {
                Some((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'))
            }
            _ => None,
        };
        out.push(code.unwrap_or(*byte));
        rest = &tail[if code.is_some() { 3 } else { 0 }..];
    }
    OsString::from_vec(out)
}

/// Where `dev` is mounted, the oldest mount first.
fn mounts_in(mountinfo: &[u8], dev: Dev) -> Vec<PathBuf> {
    let want = format!("{}:{}", dev.major, dev.minor);
    mountinfo
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|b| *b == b' ').filter(|f| !f.is_empty()).skip(2);
            (fields.next()? == want.as_bytes()).then_some(())?;
            Some(unescape(fields.nth(1)?).into())
        })
        .collect()
}

pub fn mounts_of(dev: Option<Dev>) -> Result<Vec<PathBuf>> {
    let Some(dev) = dev else {
        return Ok(Vec::new());
    };
    Ok(mounts_in(&fs::read("/proc/self/mountinfo")?, dev))
}

fn is_ours(env: &Env, path: &Path) -> bool {
    path == env.target()
        || path == Path::new(config::HOME).join("captures")
        || path == Path::new(STAGE)
}

pub fn pids() -> Vec<u32> {
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    entries
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

pub fn comm(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .map_or_else(|_| "?".into(), |name| name.trim().to_string())
}

pub fn open_files(pid: u32) -> io::Result<Vec<PathBuf>> {
    Ok(fs::read_dir(format!("/proc/{pid}/fd"))?
        .flatten()
        .map(|e| e.path())
        .collect())
}

fn uses(pid: u32, dev: Dev) -> io::Result<bool> {
    let base = PathBuf::from(format!("/proc/{pid}"));
    let mut links: Vec<_> = ["cwd", "root", "exe"].map(|n| base.join(n)).into();
    links.extend(open_files(pid)?);
    let number = dev.number();
    if links
        .iter()
        .any(|l| fs::metadata(l).is_ok_and(|st| st.dev() == number))
    {
        return Ok(true);
    }
    let maps = fs::read(base.join("maps"))?;
    let want = dev.in_maps();
    Ok(maps.split(|b| *b == b'\n').any(|line| {
        line.split(|b| *b == b' ').filter(|f| !f.is_empty()).nth(3) == Some(want.as_bytes())
    }))
}

fn users_of(dev: Dev) -> BTreeMap<u32, String> {
    pids()
        .into_iter()
        .filter(|pid| uses(*pid, dev).unwrap_or(false))
        .map(|pid| (pid, comm(pid)))
        .collect()
}

/// The names of the other programs that have a file open in `path`.
pub fn users_under(path: &Path) -> BTreeSet<String> {
    let me = std::process::id();
    pids()
        .into_iter()
        .filter(|pid| *pid != me)
        .filter(|pid| {
            let links = open_files(*pid).unwrap_or_default();
            links
                .iter()
                .any(|l| fs::read_link(l).is_ok_and(|to| to.starts_with(path)))
        })
        .map(comm)
        .collect()
}

pub fn joined(names: impl IntoIterator<Item = String>) -> String {
    names.into_iter().collect::<Vec<_>>().join(", ")
}

fn protected() -> BTreeSet<u32> {
    let mut pids = BTreeSet::from([1]);
    let mut pid = std::process::id();
    while pid > 1 && pids.insert(pid) {
        // The name in brackets can hold spaces and brackets of its own.
        let parent = fs::read(format!("/proc/{pid}/stat")).ok().and_then(|stat| {
            let stat = String::from_utf8_lossy(&stat);
            stat.rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()
        });
        pid = parent.unwrap_or(0);
    }
    pids
}

/// `false` when a program still uses the vault.
pub fn unmount(env: &Env, detach: bool) -> Result<bool> {
    for path in mounts_of(mapping())?.iter().rev() {
        if !is_ours(env, path) {
            return refused("unmount other vault mounts first");
        }
        match sys::unmount(path, detach) {
            Ok(()) => {}
            Err(libc::EBUSY) => return Ok(false),
            Err(e) if mounts_of(mapping())?.contains(path) => {
                return refused(format!("cannot unmount the vault: {}", strerror(e)));
            }
            Err(_) => {}
        }
    }
    Ok(true)
}

fn close_users(env: &Env, dev: Dev, signals: &[libc::c_int], wait: Duration) -> Result<bool> {
    let until = Instant::now() + wait;
    let spared = protected();
    let mut sent = BTreeSet::new();
    loop {
        for pid in users_of(dev).into_keys() {
            if !spared.contains(&pid) && sent.insert(pid) {
                for sig in signals {
                    // SAFETY: plain values. A program that has ended is no error.
                    unsafe { libc::kill(pid as libc::pid_t, *sig) };
                }
            }
        }
        if unmount(env, false)? {
            return Ok(true);
        }
        if Instant::now() >= until {
            return Ok(false);
        }
        signals::pause(RETRY)?;
    }
}

fn close_mapping(env: &Env, emergency: bool) -> Result<()> {
    let until = Instant::now()
        + if emergency {
            WIPE_CLOSE_WAIT
        } else {
            CLOSE_WAIT
        };
    while mapping().is_some() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return if emergency {
                Ok(())
            } else {
                refused("the vault did not close")
            };
        }
        process::run_for(env, &["cryptsetup", "close", NAME], &[], Some(left))?;
        if mapping().is_some() {
            signals::pause(RETRY)?;
        }
    }
    Ok(())
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Lock {
    /// Refuses while a program uses the vault.
    Ask,
    /// Ends the programs that use the vault.
    Force,
    /// As `Force`, but quicker, and what is still open is only detached.
    Emergency,
}

/// Also runs when the power goes: `powerfail_suo` starts it and waits up to 4 s for the mapping
/// to go, or less when the power lasts for a shorter time. Without an open vault it does nothing.
pub fn lock(env: &Env, how: Lock, container: Option<&Container>) -> Result<()> {
    let Some(dev) = mapping() else {
        adopt::forget_adopted(env);
        return Ok(());
    };
    let saved = match container {
        Some(_) => None,
        None => Container::resolve(env, None).ok(),
    };
    let emergency = how == Lock::Emergency;
    // The drive was pulled out: a sync would fail or hang, and the data has nowhere to go.
    let gone = container.or(saved.as_ref()).is_some_and(|c| !c.exists());
    if !gone {
        for path in mounts_of(Some(dev))?.iter().filter(|p| is_ours(env, p)) {
            let _ = sys::folder(path).and_then(|fd| sys::syncfs(fd.as_raw_fd()));
        }
    }
    if !unmount(env, false)? {
        if how == Lock::Ask {
            let names: BTreeSet<_> = users_of(dev).into_values().collect();
            let names = if names.is_empty() {
                "a program".into()
            } else {
                joined(names)
            };
            return refused(format!("in use by {names}. Close it, or use --force"));
        }
        let (term, kill) = if emergency {
            (WIPE_TERM_WAIT, WIPE_KILL_WAIT)
        } else {
            (TERM_WAIT, KILL_WAIT)
        };
        let closed = close_users(env, dev, &[libc::SIGTERM, libc::SIGHUP], term)?
            || close_users(env, dev, &[libc::SIGKILL], kill)?
            || ((emergency || gone) && unmount(env, true)?);
        if !closed && !emergency {
            return refused("vault still in use. Leave the folder and try again");
        }
    }
    adopt::forget_adopted(env);
    close_mapping(env, emergency)
}

pub fn unlocks<S: AsRef<OsStr>>(env: &Env, what: &str, args: &[S], keys: &[&Secret]) -> Result<()> {
    let mut argv: Vec<&OsStr> = vec![OsStr::new("cryptsetup")];
    argv.extend(args.iter().map(AsRef::as_ref));
    accepted(process::run(env, &argv, keys)?, what)
}

/// A wrong passphrase takes a second, and has a status of its own.
fn accepted(done: process::Done, what: &str) -> Result<()> {
    if done.code == 2 {
        signals::pause(Duration::from_secs(1))?;
        return Err(Error::WrongPassphrase);
    }
    done.checked(what).map(drop)
}

/// A stop waits until this is done. `losetup` cut short leaves a loop device, and `cryptsetup`
/// cut short can leave a mapping that it cannot close again.
pub fn attach(env: &Env, image: &str, key: &Secret) -> Result<()> {
    #[rustfmt::skip]
    let losetup = ["losetup", "--find", "--show", "--direct-io=on", "--sector-size", "4096", image];
    let opened = signals::uninterrupted(|| {
        let device = process::run(env, &losetup, &[])?.checked("cannot attach the vault")?;
        #[rustfmt::skip]
        let open = ["cryptsetup", "open", "--type", "luks2", "--key-file", "-", &device, NAME];
        let opened = process::run(env, &open, &[key]);
        // The mapping keeps the device until it closes.
        let _ = process::run(env, &["losetup", "-d", &device], &[]);
        opened
    })?;
    accepted(opened, "cannot open the vault")
}

pub fn mount_on(fd: RawFd) -> Result<()> {
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOATIME;
    let options = c"noinit_itable,errors=remount-ro";
    sys::mount(MAPPER_C, fd, c"ext4", flags, options)
        .map_err(|e| Error::Refused(format!("cannot mount the vault: {}", strerror(e))))
}

fn limit_dirty() {
    if let Some(dev) = mapping() {
        let bdi = PathBuf::from(format!("/sys/class/bdi/{}:{}", dev.major, dev.minor));
        let _ = fs::write(bdi.join("strict_limit"), "1")
            .and_then(|()| fs::write(bdi.join("max_bytes"), DIRTY_LIMIT.to_string()));
    }
}

/// Mounts the vault where only root can go, runs `work` on it, and takes it away again.
/// After an error, `lock` does the cleanup.
pub fn staged<T>(work: impl FnOnce(RawFd) -> Result<T>) -> Result<T> {
    let stage = Path::new(STAGE);
    if let Some(parent) = stage.parent() {
        config::make_dirs(parent, 0o700)?;
    }
    config::make_dirs(stage, 0o700)?;
    mount_on(sys::folder(stage)?.as_raw_fd())?;
    limit_dirty();
    let vault = sys::folder(stage)?;
    let out = work(vault.as_raw_fd())?;
    drop(vault);
    if sys::unmount(stage, false).is_err() {
        return refused("cannot release the temporary mount");
    }
    fs::remove_dir(stage).map_err(on(stage))?;
    Ok(out)
}

pub fn open_captures(env: &Env) -> Result<OwnedFd> {
    let home = sys::folder(&env.home())?;
    let name = c"captures";
    match sys::folder_at(home.as_raw_fd(), name) {
        Err(e) if e.is_missing() => {
            sys::mkdir_at(home.as_raw_fd(), name, 0o755)?;
            let fd = sys::folder_at(home.as_raw_fd(), name)?;
            if sys::is_root() {
                let (uid, gid) = config::owner();
                sys::fchown(fd.as_raw_fd(), uid, gid)?;
            }
            Ok(fd)
        }
        Err(e) if matches!(e.errno(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            refused(format!("{} is not a folder", env.target().display()))
        }
        done => done,
    }
}

/// The folder under the vault has to be the plain one in the home folder.
pub fn require_under(env: &Env, fd: RawFd) -> Result<()> {
    let (home, target) = (env.home(), env.target());
    let home = fs::metadata(&home).map_err(on(&home))?;
    let under = sys::fstat(fd)?;
    if under.dev != home.dev() || !under.same_file(&sys::lstat(&target)?) {
        let target = target.display();
        return refused(format!("unexpected mount or replacement at {target}"));
    }
    Ok(())
}

/// The files in `folder` that a program may still change: open for writing, or locked. The
/// lease in `adopt` decides. This also sees a lock on a file that is open for reading.
///
/// It looks at the names first, because a file of a dead network mount hangs who asks more.
pub fn files_in_use(folder: RawFd) -> BTreeSet<u64> {
    let Ok(folder) = fs::read_link(format!("/proc/self/fd/{folder}")) else {
        return BTreeSet::new();
    };
    let links = pids()
        .into_iter()
        .flat_map(|pid| open_files(pid).unwrap_or_default());
    links
        .filter(|link| fs::read_link(link).is_ok_and(|to| to.starts_with(&folder)))
        .filter_map(|link| {
            let st = fs::metadata(&link).ok()?;
            let info = link.to_string_lossy().replacen("/fd/", "/fdinfo/", 1);
            let busy = !st.is_dir() && may_change(&fs::read_to_string(info).ok()?);
            busy.then(|| st.ino())
        })
        .collect()
}

/// Reads `/proc/<pid>/fdinfo/<fd>`: the flags are octal, and each lock has a line.
fn may_change(fdinfo: &str) -> bool {
    fdinfo.lines().any(|line| match line.split_once(':') {
        Some(("flags", flags)) => i32::from_str_radix(flags.trim(), 8)
            .is_ok_and(|flags| flags & libc::O_ACCMODE != libc::O_RDONLY),
        Some(("lock", _)) => true,
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VAULT: Dev = Dev {
        major: 253,
        minor: 0,
    };

    #[test]
    fn mountinfo_gives_the_mounts_of_a_device() {
        let text = b"30 1 179:2 / / rw - ext4 /dev/root rw\n\
            98 30 253:0 / /run/cz-vault/mnt rw shared:1 - ext4 /dev/mapper/cz_vault rw\n\
            99 30 253:0 / /home/kali/captures rw - ext4 /dev/mapper/cz_vault rw\n\
            broken line\n";
        let paths = |minor| mounts_in(text, Dev { major: 253, minor });
        assert_eq!(
            paths(0),
            ["/run/cz-vault/mnt", "/home/kali/captures"].map(PathBuf::from)
        );
        assert!(paths(1).is_empty());
        assert!(mounts_of(None).unwrap().is_empty());
    }

    #[test]
    fn mountinfo_escapes_are_decoded() {
        let text = br"99 30 253:0 / /media/My\040USB\011x\134040\012/cap rw - ext4 /dev/x rw";
        assert_eq!(
            mounts_in(text, VAULT),
            [PathBuf::from("/media/My USB\tx\\040\n/cap")]
        );
        for (raw, want) in [
            (&br"\040"[..], &b" "[..]),
            (br"\04", br"\04"),
            (br"\", br"\"),
            (br"\400", br"\400"),
            (br"\089", br"\089"),
            (br"\303\274", "ü".as_bytes()),
            (b"", b""),
        ] {
            assert_eq!(unescape(raw).as_bytes(), want);
        }
    }

    #[test]
    fn the_mounts_of_the_vault_are_known_by_name() {
        let env = Env::with(&[("CZ_VAULT_HOME", Path::new("/tmp/x/home/"))]);
        for path in ["/tmp/x/home/captures", "/home/kali/captures", STAGE] {
            assert!(is_ours(&env, Path::new(path)), "{path}");
        }
        assert!(!is_ours(&env, Path::new("/mnt")));
        assert!(!is_ours(&Env::default(), Path::new("/tmp/x/home/captures")));
    }

    #[test]
    fn this_program_and_the_ones_above_it_are_spared() {
        let spared = protected();
        // SAFETY: always succeeds.
        let parent = unsafe { libc::getppid() } as u32;
        assert!([1, std::process::id(), parent]
            .iter()
            .all(|pid| spared.contains(pid)));
    }

    #[test]
    fn device_numbers_have_the_form_of_each_file() {
        assert_eq!(Dev::parse("253:0\n"), Some(VAULT));
        assert_eq!(Dev::parse("253"), None);
        assert_eq!(VAULT.in_maps(), "fd:00");
        assert_eq!(VAULT.number(), libc::makedev(253, 0));
    }

    #[test]
    fn a_program_shows_up_under_the_folder_that_it_has_a_file_in() {
        let exe = std::env::current_exe().unwrap();
        let folder = exe.parent().unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("20")
            .stdin(fs::File::open(&exe).unwrap())
            .spawn()
            .unwrap();
        let (inside, beside) = (users_under(folder), users_under(&folder.join("no-such")));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(inside.contains("sleep"), "{inside:?}");
        assert!(!beside.contains("sleep"), "{beside:?}");
    }

    #[test]
    fn fdinfo_tells_writers_and_locks_from_readers() {
        for (text, want) in [
            ("pos:\t0\nflags:\t0100000\nmnt_id:\t30\n", false),
            ("pos:\t0\nflags:\t0100001\nmnt_id:\t30\n", true),
            ("pos:\t0\nflags:\t02100002\n", true),
            (
                "flags:\t0100000\nlock:\t1: FLOCK  ADVISORY  WRITE 1 00:2b:7 0 EOF\n",
                true,
            ),
            ("", false),
        ] {
            assert_eq!(may_change(text), want, "{text:?}");
        }
    }

    #[test]
    fn a_lock_is_done_long_before_the_power_goes() {
        let unit = include_str!("../../../../overlays/systemd/cz-vault-shutdown.service");
        let limit = unit
            .lines()
            .find_map(|l| l.strip_prefix("TimeoutStartSec="))
            .unwrap();
        let limit = Duration::from_secs(limit.parse().unwrap());
        assert!(TERM_WAIT + KILL_WAIT + CLOSE_WAIT < limit);
        assert!(WIPE_TERM_WAIT + WIPE_KILL_WAIT + WIPE_CLOSE_WAIT < Duration::from_secs(1));
        let driver = include_str!("../../../../src/powerfail_suo.c");
        let wait = driver
            .lines()
            .find_map(|l| l.strip_prefix("#define HELPER_MAX_MS"))
            .and_then(|l| l.trim().strip_suffix('U'))
            .unwrap();
        let wait = Duration::from_millis(wait.parse().unwrap());
        assert!(TERM_WAIT + KILL_WAIT + CLOSE_WAIT < wait);
    }
}
