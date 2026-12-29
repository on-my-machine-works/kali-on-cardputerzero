//! The emergency wipe PIN: a salted hash of it, and what happens when somebody types it.

use std::ffi::{CStr, OsStr, OsString};
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::time::Duration;

use cz_os::{conf, signals};

use super::config::{self, owner, Container, Env, HUB_PATH, RAM_CAPTURES, REBOOT_CMD, STEALTH_CMD};
use super::error::{refused, Result};
use super::kdf;
use super::mounts::{self, Lock};
use super::process;
use super::secret::{chars, scrub, Secret, MAX_PASSPHRASE};
use super::sys;
use super::MIB;

pub const MIN_PIN: usize = 4;
const MAX_EDIT_DISTANCE: usize = 2;
const COST: kdf::Cost = (16384, 8, 1);
const MAX_MEMORY: usize = 64 << 20;
const MAX_FILE: usize = 4096;
/// The largest LUKS2 header, with its keyslots.
pub const LUKS_HEADER: u64 = 16 * MIB;
const POSTURE: &str = "/etc/default/cz-stealth";
const ERASE_WAIT: Duration = Duration::from_millis(1200);

const HISTORY: [&CStr; 3] = [c".bash_history", c".zsh_history", c".lesshst"];
const KEPT_IN_TMP: [&[u8]; 5] = [
    b".X11-unix",
    b".ICE-unix",
    b".XIM-unix",
    b".font-unix",
    b".Test-unix",
];
const OUR_TMP: [&[u8]; 3] = [b"cz-", b"cz_", b"flipctl-"];

fn hamming(a: &[u32], b: &[u32]) -> usize {
    a.iter().zip(b).filter(|(a, b)| a != b).count()
}

fn levenshtein(a: &[u32], b: &[u32]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, y) in b.iter().enumerate() {
            row.push(
                (prev[j + 1] + 1)
                    .min(row[j] + 1)
                    .min(prev[j] + usize::from(x != y)),
            );
        }
        prev = row;
    }
    prev[b.len()]
}

/// The PIN has to be hard to type by mistake for the passphrase.
pub fn check_pin(passphrase: &Secret, pin: &Secret) -> Result<()> {
    if pin.bytes().len() > MAX_PASSPHRASE {
        return refused("the wipe PIN is too long");
    }
    let (mut a, mut b) = (chars(passphrase.bytes()), chars(pin.bytes()));
    let near = a.len() == b.len() && hamming(&a, &b) <= MAX_EDIT_DISTANCE;
    let near = near || levenshtein(&a, &b) <= MAX_EDIT_DISTANCE;
    let (same, short) = (a == b, b.len() < MIN_PIN);
    scrub(&mut a);
    scrub(&mut b);
    if short {
        return refused(format!("wipe PIN must be at least {MIN_PIN} characters"));
    }
    if same {
        return refused("wipe PIN must not equal the vault passphrase");
    }
    if near {
        return refused("wipe PIN is too close to the vault passphrase");
    }
    Ok(())
}

fn as_json(salt: &[u8], hash: &[u8]) -> String {
    let ((n, r, p), salt, hash) = (COST, kdf::hex(salt), kdf::hex(hash));
    format!(
        "{{\"version\": 1, \"kdf\": \"scrypt\", \"n\": {n}, \"r\": {r}, \"p\": {p}, \
         \"salt\": \"{salt}\", \"verifier\": \"{hash}\"}}\n"
    )
}

pub fn store_pin(env: &Env, container: &Container, pin: &Secret) -> Result<()> {
    let base = env.state_dir();
    let mode = if base == Path::new(config::VAULT_DIR) {
        0o755
    } else {
        0o700
    };
    config::make_dirs(&base, mode)?;
    let salt = cz_os::random::<16>()?;
    let mut hash = [0; 32];
    if kdf::scrypt(pin.bytes(), &salt, COST, MAX_MEMORY, &mut hash).is_none() {
        return refused("not enough memory for the wipe PIN");
    }
    config::replace_file(
        &env.wipe_pin(&container.path),
        &as_json(&salt, &hash),
        0o600,
    )?;
    sys::fsync(sys::folder(&base)?.as_raw_fd())
}

/// One value of the flat object that `as_json` writes: a number, or a string with no escapes.
fn field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let inside = json.trim().strip_prefix('{')?.strip_suffix('}')?;
    inside.split(',').find_map(|pair| {
        let (name, value) = pair.split_once(':')?;
        (name.trim().strip_prefix('"')?.strip_suffix('"')? == key).then_some(())?;
        let value = value.trim();
        Some(
            value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value),
        )
    })
}

fn matches_file(json: &str, candidate: &[u8]) -> Option<bool> {
    let number = |key| field(json, key)?.parse::<usize>().ok();
    let (n, r, p) = (number("n")?, number("r")?, number("p")?);
    let fair = (1024..=65536).contains(&n) && (1..=16).contains(&r) && (1..=4).contains(&p);
    if field(json, "kdf")? != "scrypt" || !fair {
        return None;
    }
    let salt = kdf::unhex(field(json, "salt")?)?;
    let want: [u8; 32] = kdf::unhex(field(json, "verifier")?)?.try_into().ok()?;
    if salt.len() < 16 {
        return None;
    }
    let mut got = [0; 32];
    let same = kdf::scrypt(candidate, &salt, (n, r, p), MAX_MEMORY, &mut got)
        .map(|()| kdf::same(&got, &want));
    scrub(&mut got);
    same
}

pub fn matches_pin(env: &Env, container: &Container, candidate: &Secret) -> bool {
    let candidate = candidate.bytes();
    if !(MIN_PIN..=MAX_PASSPHRASE).contains(&candidate.len()) {
        return false;
    }
    let read = || {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let file = sys::open(&env.wipe_pin(&container.path), flags, 0).ok()?;
        let st = sys::fstat(file.as_raw_fd()).ok()?;
        if !st.is_file() || st.mode & 0o077 != 0 {
            return None;
        }
        let mut buf = vec![0; MAX_FILE];
        let n = sys::read(file.as_raw_fd(), &mut buf).ok()?;
        buf.truncate(n);
        matches_file(&String::from_utf8(buf).ok()?, candidate)
    };
    read().unwrap_or(false)
}

pub fn pin_is_set(env: &Env, container: &Container) -> bool {
    sys::lstat(&env.wipe_pin(&container.path)).is_ok()
}

pub fn clear_pin(env: &Env, container: &Container) {
    erase_file(&env.wipe_pin(&container.path));
}

/// Overwrites a file and deletes it. A link, or a file with another name, is only unlinked.
fn erase_at(dir: RawFd, name: &CStr) -> Result<()> {
    let Some(st) = sys::if_there(sys::stat_at(dir, name))? else {
        return Ok(());
    };
    if st.is_file() && st.nlink == 1 && st.size > 0 {
        let flags = libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let _ = sys::open_at(dir, name, flags, 0).and_then(|file| {
            let fd = file.as_raw_fd();
            if sys::fstat(fd)?.ino == st.ino {
                sys::overwrite(fd, st.size, |_| Ok(()))?;
                sys::fsync(fd)?;
            }
            Ok(())
        });
    }
    sys::if_there(sys::unlink_at(dir, name)).map(drop)
}

fn erase_file(path: &Path) {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let _ = sys::cstr(name).and_then(|name| {
        let dir = sys::folder(parent)?;
        erase_at(dir.as_raw_fd(), &name)?;
        sys::fsync(dir.as_raw_fd())
    });
}

fn remove_tree(parent: RawFd, name: &CStr) -> Result<()> {
    let dir = sys::folder_at(parent, name)?;
    let fd = dir.as_raw_fd();
    for child in sys::list(fd)? {
        match sys::if_there(sys::stat_at(fd, &child))? {
            Some(st) if st.is_dir() => remove_tree(fd, &child)?,
            Some(_) => erase_at(fd, &child)?,
            None => {}
        }
    }
    let _ = sys::rmdir_at(parent, name);
    Ok(())
}

fn remove_any(dir: RawFd, name: &CStr, is_dir: bool) -> Result<()> {
    if is_dir {
        remove_tree(dir, name)
    } else {
        erase_at(dir, name)
    }
}

/// `all` is for the folder of a test.
fn clear_tmp(path: &Path, uid: u32, all: bool) -> Result<()> {
    let dir = sys::folder(path)?;
    let fd = dir.as_raw_fd();
    let dev = sys::fstat(fd)?.dev;
    for name in sys::list(fd)? {
        let bytes = name.to_bytes();
        if !all && (KEPT_IN_TMP.contains(&bytes) || bytes.starts_with(b"systemd-private-")) {
            continue;
        }
        let Some(st) = sys::if_there(sys::stat_at(fd, &name))? else {
            continue;
        };
        let ours = all || st.uid == uid || OUR_TMP.iter().any(|p| bytes.starts_with(p));
        if ours && st.dev == dev {
            remove_any(fd, &name, st.is_dir())?;
        }
    }
    Ok(())
}

fn is_runtime_trace(bytes: &[u8]) -> bool {
    matches!(
        bytes,
        b"cz-targets.json"
            | b"cz-targets.json.lock"
            | b"cz-mesh-inbox.jsonl"
            | b"cz-mesh-inbox.jsonl.drain"
            | b"cz-mesh-status.json"
            | b"cz-mesh-link.lock"
            | b"cz-mesh-outbox.sock"
            | b"cz-mesh-pipe.state.json"
            | b"cz-wardrive-alerts.jsonl"
    ) || bytes.starts_with(b".cz-targets.json.")
        || bytes.starts_with(b".cz-mesh-")
        || bytes.starts_with(b"cz-mesh-inbox.jsonl.")
        || bytes.starts_with(b"cz-mesh-status.json.")
        || bytes.starts_with(b"cz-mesh-pipe.state.json.")
        || bytes.starts_with(b".cz-wardrive-alerts.jsonl.")
}

/// The recent values, the texts that wait for Mesh, and the captures that the apps keep in RAM
/// while the vault is locked.
fn clear_runtime(path: &Path) -> Result<()> {
    let dir = sys::folder(path)?;
    let fd = dir.as_raw_fd();
    for name in sys::list(fd)? {
        let bytes = name.to_bytes();
        if is_runtime_trace(bytes) {
            let _ = sys::if_there(sys::stat_at(fd, &name)).and_then(|st| match st {
                Some(st) => remove_any(fd, &name, st.is_dir()),
                None => Ok(()),
            });
        } else if name.as_c_str() == RAM_CAPTURES {
            let _ = sys::stat_at(fd, &name).and_then(|st| remove_any(fd, &name, st.is_dir()));
        }
    }
    sys::fsync(fd)
}

fn clear_runtimes(env: &Env, uid: u32) {
    if let Some(hub) = env.get(HUB_PATH) {
        let mut lock = hub.to_owned();
        lock.push(".lock");
        erase_file(Path::new(hub));
        erase_file(Path::new(&lock));
    }
    let clear = |path: &OsStr| drop(clear_runtime(Path::new(path)));
    env.own_runtime().map(clear);
    if !env.harness() {
        for uid in std::collections::BTreeSet::from([uid, 1000]) {
            clear(OsStr::new(&format!("/run/user/{uid}")));
        }
        return;
    }
    env.own_xdg_runtime().map(clear);
    if let Some(tmp) = env.own_tmp() {
        for sub in ["", "/run/user", "/user"] {
            let mut path = tmp.to_owned();
            if !sub.is_empty() {
                path.push(format!("{sub}/{uid}"));
            }
            clear(&path);
        }
    }
    env.own_home().map(clear);
}

fn clear_histories(home: &Path) -> Result<()> {
    let dir = sys::folder(home)?;
    for name in HISTORY {
        erase_at(dir.as_raw_fd(), name)?;
    }
    sys::fsync(dir.as_raw_fd())
}

/// The records that `cz-boot-status persist on` saves.
fn clear_boots(var_lib: &Path) -> Result<()> {
    let dir = sys::folder(var_lib)?;
    remove_tree(dir.as_raw_fd(), c"cz-boot")?;
    sys::fsync(dir.as_raw_fd())
}

/// Stealth for the wipe, or Passive if it is already on.
fn posture(saved: &str) -> &'static str {
    let get = |key| conf::get(saved, key).unwrap_or_default();
    match get("STEALTH_MODE") {
        "passive" => "passive",
        "on" | "stealth" if get("PASSIVE_MODE") == "on" => "passive",
        _ => "on",
    }
}

fn wipe_posture(env: &Env) -> &'static str {
    if env.harness() {
        return "on";
    }
    let saved = std::fs::read(POSTURE).unwrap_or_default();
    posture(&String::from_utf8_lossy(&saved))
}

/// `None` when the hook must not run. A test names its own command.
fn hook(
    env: &Env,
    named: Option<&OsStr>,
    usual: &[&str],
    arg: Option<&str>,
    is_there: &dyn Fn(&str) -> bool,
) -> Option<Vec<OsString>> {
    if let Some(command) = named {
        let mut words = process::split_words(command.to_str()?)?;
        if words.len() == 1 {
            words.extend(arg.map(OsString::from));
        }
        return Some(words).filter(|w| !w.is_empty());
    }
    let may = !env.harness() && is_there(usual[0]);
    may.then(|| usual.iter().map(OsString::from).collect())
}

fn executable(path: &str) -> bool {
    // SAFETY: the path ends with NUL.
    sys::cstr(path).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::X_OK) } == 0)
}

type Runner<'a> = &'a mut dyn FnMut(&[OsString], Duration) -> Result<bool>;

fn reboot(env: &Env, is_there: &dyn Fn(&str) -> bool, run: Runner) -> Result<()> {
    let named = env.raw(REBOOT_CMD);
    if let Some(argv) = hook(env, named, &["/usr/bin/cz-boot-stock"], None, is_there) {
        if run(&argv, Duration::from_secs(30))? {
            return Ok(());
        }
    }
    if named.is_some() {
        return Ok(());
    }
    // A card with only Kali has no Stock OS to boot. A restart still clears the RAM.
    for usual in [&["/usr/bin/systemctl", "reboot"][..], &["/usr/sbin/reboot"]] {
        if let Some(argv) = hook(env, None, usual, None, is_there) {
            if run(&argv, Duration::from_secs(10))? {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Makes the data unreadable: `erase` drops the keyslots, and zeros over the header do it
/// when that fails or hangs.
fn revoke_keys(container: &Container, erase: impl FnOnce() -> bool) -> Result<()> {
    let erased = erase();
    let file = sys::open(
        Path::new(&container.path),
        libc::O_RDWR | libc::O_NOFOLLOW,
        0,
    )?;
    let fd = file.as_raw_fd();
    if !erased {
        // The salts and the first keyslot are in the first MiB: sync it before the rest.
        sys::overwrite(fd, LUKS_HEADER.min(sys::fstat(fd)?.size), sys::fsync)?;
    }
    sys::fsync(fd)
}

fn cryptsetup_erase(env: &Env, container: &Container) -> bool {
    let argv = ["cryptsetup", "erase", "--batch-mode", &container.path];
    let done = process::run_for(env, &argv, &[], Some(ERASE_WAIT));
    done.is_ok_and(|done| done.is_some_and(|done| done.code == 0))
}

/// Closes the vault, destroys its keys, removes the traces, and restarts into Stock OS. A step
/// that fails does not stop the next one, and neither does a signal before the restart.
pub fn wipe(env: &Env, container: &Container) -> Result<()> {
    wipe_with(env, container, || cryptsetup_erase(env, container))
}

fn wipe_with(env: &Env, container: &Container, erase: impl FnOnce() -> bool) -> Result<()> {
    signals::uninterrupted(|| {
        let _ = mounts::lock(env, Lock::Emergency, Some(container));
        if sys::is_root() {
            let _ = guard_captures(env);
        }
        let revoked = !container.exists()
            || container
                .check_file("missing")
                .and_then(|()| revoke_keys(container, erase))
                .is_ok();
        // Without the PIN, nobody could try again.
        if revoked {
            clear_pin(env, container);
        }
        let uid = owner().0;
        let _ = clear_tmp(&env.tmp(), uid, env.own_tmp().is_some());
        clear_runtimes(env, uid);
        let _ = clear_histories(&env.home());
        let _ = clear_boots(&env.var_lib());
        let usual = ["/usr/bin/cz-stealth", wipe_posture(env)];
        if let Some(argv) = hook(env, env.raw(STEALTH_CMD), &usual, Some("on"), &executable) {
            let _ = process::quiet(env, &argv, Duration::from_secs(5));
        }
    });
    signals::forget();
    reboot(env, &executable, &mut |argv, limit| {
        process::quiet(env, argv, limit)
    })
}

/// Later captures must not land on the card in plain text.
fn guard_captures(env: &Env) -> Result<()> {
    let under = mounts::open_captures(env)?;
    if !mounts::mounts_of(mounts::mapping())?.contains(&env.target()) {
        sys::set_immutable(under.as_raw_fd(), true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    use super::super::testing::Temp;
    use super::*;

    const PASSPHRASE: &[u8] = b"correct-horse-88";
    /// A file that a release before this one wrote for the PIN `9911`.
    const OLD_FILE: &str =
        "{\"version\": 1, \"kdf\": \"scrypt\", \"n\": 16384, \"r\": 8, \"p\": 1, \
        \"salt\": \"000102030405060708090a0b0c0d0e0f\", \"verifier\": \
        \"ac624fe81ac67bac0874ff59eb223a1bea56914ac982c384f2581f8c202580cb\"}\n";

    struct Rig {
        temp: Temp,
        env: Env,
        container: Container,
        log: PathBuf,
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let temp = Temp::new(name);
            for dir in ["home/captures", "tmp", "runtime", "usb"] {
                temp.dir(dir);
            }
            let log = temp.path("events.log");
            let script = |name: &str| {
                let path = temp.path(name);
                let text = format!("#!/bin/sh\necho \"{name}:$*\" >> '{}'\n", log.display());
                fs::write(&path, text).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                path
            };
            let env = Env::with(&[
                ("CZ_VAULT_HOME", &temp.path("home")),
                ("CZ_VAULT_TMP", &temp.path("tmp")),
                ("CZ_VAULT_RUNTIME_DIR", &temp.path("runtime")),
                (STEALTH_CMD, &script("stealth")),
                (REBOOT_CMD, &script("reboot")),
            ]);
            let container = Container {
                path: temp.path("usb/vault.img").to_str().unwrap().into(),
                explicit: true,
            };
            Self {
                temp,
                env,
                container,
                log,
            }
        }

        fn events(&self) -> Vec<String> {
            let text = fs::read_to_string(&self.log).unwrap_or_default();
            text.lines().map(str::to_string).collect()
        }
    }

    fn pin(bytes: &[u8]) -> Secret {
        Secret::from(bytes)
    }

    #[test]
    fn a_pin_that_is_short_or_near_the_passphrase_is_refused() {
        for (candidate, why) in [
            (&b""[..], "at least 4"),
            (b"9", "at least 4"),
            (b"999", "at least 4"),
            ("äöü".as_bytes(), "at least 4"),
            (PASSPHRASE, "must not equal"),
            (b"correct-horse-89", "too close"),
            (b"correct-horse-99", "too close"),
            (b"correct-horse-8", "too close"),
            (b"correct-horse-", "too close"),
            (b"correct-horse-88x", "too close"),
            (b"correct-horse-88xy", "too close"),
            (b"orrect-horse-88c", "too close"),
            (b"ocrrect-horse-88", "too close"),
            (&[b'x'; 256], "too long"),
        ] {
            let told = check_pin(&pin(PASSPHRASE), &pin(candidate))
                .unwrap_err()
                .to_string();
            assert!(told.contains(why), "{candidate:?}: {told}");
        }
        for good in [&b"9911"[..], b"correct-horse-999", b"horse-battery"] {
            assert!(check_pin(&pin(PASSPHRASE), &pin(good)).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn edit_distances_are_the_usual_ones() {
        let text = |s: &str| chars(s.as_bytes());
        for (a, b, want) in [
            ("", "", 0),
            ("", "abc", 3),
            ("kitten", "sitting", 3),
            ("ab", "ba", 2),
        ] {
            assert_eq!(levenshtein(&text(a), &text(b)), want, "{a} {b}");
            assert_eq!(levenshtein(&text(b), &text(a)), want, "{b} {a}");
        }
        assert_eq!(hamming(&text("üb"), &text("ub")), 1);
    }

    #[test]
    fn a_pin_set_by_an_earlier_release_still_wipes() {
        assert_eq!(matches_file(OLD_FILE, b"9911"), Some(true));
        assert_eq!(matches_file(OLD_FILE, b"9912"), Some(false));
        let hash = kdf::unhex(field(OLD_FILE, "verifier").unwrap()).unwrap();
        let salt = kdf::unhex(field(OLD_FILE, "salt").unwrap()).unwrap();
        assert_eq!(
            as_json(&salt, &hash),
            OLD_FILE,
            "an earlier release reads our file too"
        );
        for (from, to) in [
            ("scrypt", "argon2"),
            ("16384", "16383"),
            ("16384", "131072"),
            ("16384", "65536"),
            ("16384", "1"),
            ("16384", "-16384"),
            ("16384", "1e4"),
            ("16384", "18446744073709551616"),
            ("\"r\": 8", "\"r\": 0"),
            ("\"r\": 8", "\"r\": 17"),
            ("\"r\": 8", "\"r\": 9223372036854775808"),
            ("\"p\": 1", "\"p\": 0"),
            ("\"p\": 1", "\"p\": 5"),
            ("\"p\": 1", "\"p\": 18446744073709551615"),
            ("0c0d0e0f", ""),
            ("2580cb", ""),
            ("\"n\"", "\"m\""),
            ("}", ""),
        ] {
            assert_eq!(
                matches_file(&OLD_FILE.replace(from, to), b"9911"),
                None,
                "{from} {to}"
            );
        }
    }

    #[test]
    fn a_pin_is_kept_as_a_private_salted_hash() {
        let rig = Rig::new("pin-file");
        store_pin(&rig.env, &rig.container, &pin(b"wipe-9911")).unwrap();
        let path = rig.env.wipe_pin(&rig.container.path);
        let first = fs::read_to_string(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
        assert!(!first.contains("wipe-9911"));
        let matches = |candidate| matches_pin(&rig.env, &rig.container, &pin(candidate));
        assert!(matches(b"wipe-9911"));
        assert!(!matches(b"wipe-9912") && !matches(b"") && !matches(b"wip"));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!matches(b"wipe-9911"), "others could have changed it");
        store_pin(&rig.env, &rig.container, &pin(b"wipe-9911")).unwrap();
        assert_ne!(
            fs::read_to_string(&path).unwrap(),
            first,
            "each salt is new"
        );
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        clear_pin(&rig.env, &rig.container);
        assert!(!pin_is_set(&rig.env, &rig.container));
    }

    #[test]
    fn a_wipe_goes_on_when_the_erase_fails() {
        let rig = Rig::new("wipe-zero");
        store_pin(&rig.env, &rig.container, &pin(b"9911")).unwrap();
        fs::write(&rig.container.path, vec![0xA5; 17 * MIB as usize]).unwrap();
        fs::write(rig.temp.path("home/.bash_history"), "secret\n").unwrap();
        let boots = rig.env.state_dir().join("cz-boot");
        fs::create_dir(&boots).unwrap();
        fs::write(boots.join("persist"), "").unwrap();
        fs::write(boots.join("boots.log"), "prev_stop=first\n").unwrap();
        let mut log = fs::File::open(boots.join("boots.log")).unwrap();
        wipe_with(&rig.env, &rig.container, || false).unwrap();
        let mut left = String::new();
        log.read_to_string(&mut left).unwrap();
        assert_eq!(left, "\0".repeat(16));
        assert!(!boots.exists());
        let image = fs::read(&rig.container.path).unwrap();
        let (header, data) = image.split_at(LUKS_HEADER as usize);
        assert!(header.iter().all(|b| *b == 0) && data.iter().all(|b| *b == 0xA5));
        assert!(!pin_is_set(&rig.env, &rig.container));
        assert!(!rig.temp.path("home/.bash_history").exists());
        assert_eq!(rig.events(), ["stealth:on", "reboot:"]);
    }

    #[test]
    fn the_pin_stays_when_the_keys_could_not_be_erased() {
        let rig = Rig::new("wipe-stays");
        store_pin(&rig.env, &rig.container, &pin(b"9911")).unwrap();
        fs::create_dir(&rig.container.path).unwrap();
        wipe_with(&rig.env, &rig.container, || unreachable!()).unwrap();
        assert!(pin_is_set(&rig.env, &rig.container));
        assert_eq!(rig.events(), ["stealth:on", "reboot:"]);
    }

    #[test]
    fn a_wipe_clears_the_traces_and_follows_no_link() {
        let rig = Rig::new("wipe-traces");
        let keep = rig.temp.path("elsewhere");
        fs::create_dir(&keep).unwrap();
        fs::write(keep.join("file"), "kept").unwrap();
        for file in [
            "runtime/cz-targets.json",
            "runtime/.cz-targets.json.tmp.1",
            "runtime/cz-mesh-inbox.jsonl",
            "runtime/cz-mesh-inbox.jsonl.drain",
            "runtime/.cz-mesh-inbox.jsonl.tmp.2.0",
            "runtime/cz-mesh-status.json",
            "runtime/.cz-mesh-status.json.tmp.2.1",
            "runtime/cz-mesh-link.lock",
            "runtime/cz-mesh-pipe.state.json",
            "runtime/.cz-mesh-pipe.state.json.tmp.2.2",
            "runtime/cz-wardrive-alerts.jsonl",
            "runtime/.cz-wardrive-alerts.jsonl.tmp.2.3",
            "runtime/wayland-1",
            "home/.zsh_history",
            "home/notes",
            "tmp/any",
        ] {
            fs::write(rig.temp.path(file), "x").unwrap();
        }
        let rt_dir = sys::folder(&rig.temp.path("runtime")).unwrap();
        let sock_via_fd = format!("/proc/self/fd/{}/cz-mesh-outbox.sock", rt_dir.as_raw_fd());
        let _sock = std::os::unix::net::UnixListener::bind(sock_via_fd).unwrap();
        fs::create_dir_all(rig.temp.path("tmp/cz-pktlens/sub")).unwrap();
        fs::write(rig.temp.path("tmp/cz-pktlens/sub/a.tmp"), "x").unwrap();
        fs::create_dir_all(rig.temp.path("runtime/cz-loot/nfc")).unwrap();
        fs::write(rig.temp.path("runtime/cz-loot/nfc/card"), "x").unwrap();
        for link in ["tmp/cz-link", "runtime/cz-loot/link"] {
            symlink(&keep, rig.temp.path(link)).unwrap();
        }
        wipe_with(&rig.env, &rig.container, || false).unwrap();
        let names = |dir: &str| {
            let entries = fs::read_dir(rig.temp.path(dir)).unwrap();
            let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
            names.sort();
            names
        };
        assert_eq!(names("runtime"), ["wayland-1"]);
        assert!(names("tmp").is_empty());
        assert_eq!(names("home"), ["captures", "notes"]);
        assert_eq!(fs::read(keep.join("file")).unwrap(), b"kept");

        symlink(&keep, rig.temp.path("runtime/cz-loot")).unwrap();
        clear_runtime(&rig.temp.path("runtime")).unwrap();
        assert_eq!(names("runtime"), ["wayland-1"]);
        assert!(keep.join("file").exists());
    }

    #[test]
    fn in_tmp_only_the_files_of_the_user_and_our_apps_go() {
        let temp = Temp::new("wipe-tmp");
        for name in [
            "cz-a",
            "cz_b",
            "flipctl-c",
            "other",
            ".X11-unix",
            "systemd-private-x",
        ] {
            fs::write(temp.path(name), "x").unwrap();
        }
        let nobody = u32::MAX;
        clear_tmp(&temp.path(""), nobody, false).unwrap();
        for (name, stays) in [
            ("cz-a", false),
            ("cz_b", false),
            ("flipctl-c", false),
            ("other", true),
        ] {
            assert_eq!(temp.path(name).exists(), stays, "{name}");
        }
        clear_tmp(&temp.path(""), sys::effective_ids().0, false).unwrap();
        let mut left: Vec<_> = fs::read_dir(temp.path(""))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, [".X11-unix", "systemd-private-x"]);
    }

    const STOCK: &str = "/usr/bin/cz-boot-stock";
    const SYSTEMCTL: &str = "/usr/bin/systemctl";
    const REBOOT: &str = "/usr/sbin/reboot";

    /// The commands of a restart. Nothing runs, so this cannot restart the computer.
    fn restart(env: &Env, there: &[&str], failing: &[&str]) -> Vec<Vec<OsString>> {
        let mut ran = Vec::new();
        let mut run = |argv: &[OsString], _: Duration| {
            ran.push(argv.to_vec());
            Ok(!failing.iter().any(|f| argv[0] == *f))
        };
        reboot(env, &|path| there.contains(&path), &mut run).unwrap();
        ran
    }

    #[test]
    fn a_wipe_restarts_kali_when_there_is_no_stock_os() {
        let all = [STOCK, SYSTEMCTL, REBOOT];
        for (there, failing, want) in [
            (&all[..], &[][..], &[&[STOCK][..]][..]),
            (&all[1..], &[], &[&[SYSTEMCTL, "reboot"]]),
            (&all, &[STOCK], &[&[STOCK], &[SYSTEMCTL, "reboot"]]),
            (
                &all[1..],
                &[SYSTEMCTL],
                &[&[SYSTEMCTL, "reboot"], &[REBOOT]],
            ),
        ] {
            assert_eq!(
                restart(&Env::default(), there, failing),
                want,
                "{there:?} {failing:?}"
            );
        }
    }

    #[test]
    fn the_hook_of_a_test_replaces_every_restart() {
        let all = [STOCK, SYSTEMCTL, REBOOT];
        let env = Env::default().and(REBOOT_CMD, "/bin/false");
        assert_eq!(restart(&env, &all, &["/bin/false"]), [["/bin/false"]]);
        assert!(restart(&Env::default().and(REBOOT_CMD, ""), &all, &[]).is_empty());
        let elsewhere = Env::with(&[("CZ_VAULT_HOME", Path::new("/tmp/x"))]);
        assert!(restart(&elsewhere, &all, &[]).is_empty());
        let argv = |cmd: &str| {
            hook(
                &Env::default(),
                Some(OsStr::new(cmd)),
                &["/x"],
                Some("on"),
                &|_| true,
            )
        };
        assert_eq!(argv("/a").unwrap(), ["/a", "on"]);
        assert_eq!(argv("/a b").unwrap(), ["/a", "b"]);
        assert!(argv("").is_none() && argv("'").is_none());
    }

    #[test]
    fn a_wipe_keeps_passive() {
        for (saved, want) in [
            ("", "on"),
            ("STEALTH_MODE=off\nPASSIVE_MODE=off\n", "on"),
            ("STEALTH_MODE=on\nPASSIVE_MODE=on\n", "passive"),
            ("STEALTH_MODE=passive\n", "passive"),
            ("STEALTH_MODE=on\n", "on"),
            ("STEALTH_MODE=off\nPASSIVE_MODE=on\n", "on"),
            (
                "STEALTH_MODE=\"stealth\"\nPASSIVE_MODE=on # lab rule\n",
                "passive",
            ),
        ] {
            assert_eq!(posture(saved), want, "{saved:?}");
        }
        let elsewhere = Env::with(&[("CZ_VAULT_HOME", Path::new("/tmp/x"))]);
        assert_eq!(wipe_posture(&elsewhere), "on");
    }

    #[test]
    fn erasing_overwrites_a_file_but_not_its_other_name() {
        let temp = Temp::new("wipe-erase");
        let (one, two) = (temp.path("one"), temp.path("two"));
        fs::write(&one, "secret").unwrap();
        let held = fs::File::open(&one).unwrap();
        erase_file(&one);
        assert!(!one.exists());
        assert_eq!(std::io::read_to_string(held).unwrap(), "\0".repeat(6));
        fs::write(&one, "secret").unwrap();
        fs::hard_link(&one, &two).unwrap();
        erase_file(&one);
        assert!(!one.exists());
        assert_eq!(fs::read(&two).unwrap(), b"secret");
        erase_file(&temp.path("missing/file"));
    }

    #[test]
    fn names_given_by_bytes_are_erased_too() {
        let temp = Temp::new("wipe-bytes");
        let odd = temp.path("").join(OsStr::from_bytes(b"cz-\xff"));
        fs::write(&odd, "x").unwrap();
        clear_tmp(&temp.path(""), u32::MAX, false).unwrap();
        assert!(!odd.exists());
    }
}
