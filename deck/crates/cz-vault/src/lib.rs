//! `cz-vault`: keeps `~/captures` in an encrypted LUKS2 file that is opened on demand.
//!
//! No daemon: each command runs, and ends. `cryptsetup` does the encryption.

mod adopt;
mod conf;
mod config;
mod error;
mod kdf;
mod migrate;
mod mounts;
mod process;
mod secret;
mod status;
mod sys;
mod wipe;

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use cz_os::signals;

use config::{owner, Container, Env, IMAGE, NEW_IMAGE, VAULT_DIR};
use error::{on, refused, Error, Result};
use migrate::Copied;
use mounts::Lock;
use secret::{check_new, on_a_terminal, read_secrets, Secret};
use wipe::LUKS_HEADER;

const MIB: u64 = 1 << 20;
const MIN_MB: u64 = 64;
const MAX_MB: u64 = 65536;
const KEEP_FREE: u64 = 512 * MIB;
const WRONG_USAGE: u8 = 64;

// A default Argon2 benchmark can exhaust the CM0. Fix both RAM and time cost.
#[rustfmt::skip]
const KDF: [&str; 8] = [
    "--pbkdf", "argon2id", "--pbkdf-memory", "32768",
    "--pbkdf-parallel", "2", "--pbkdf-force-iterations", "4",
];
#[rustfmt::skip]
const CIPHER: [&str; 6] = [
    "--cipher", "xchacha20,aes-adiantum-plain64", "--key-size", "256", "--sector-size", "4096",
];

const USAGE: &str = "\
cz-vault - Keep ~/captures in an encrypted LUKS2 file, opened on demand.

Usage:
  cz-vault status [--json] [--container <path>]            # No root needed
  sudo cz-vault init --size-mb N [--container <path>]      # Passphrase on stdin. Moves ~/captures in
  sudo cz-vault open [--no-adopt-loot] [--container <path>]  # Passphrase on stdin. Then moves
                                                           # the captures kept in RAM into the vault
  sudo cz-vault unlock ...                                 # Alias for open
  sudo cz-vault adopt-loot [--container <path>]            # Moves the RAM captures of an open vault
  sudo cz-vault lock [--force] [--container <path>]        # --force first closes programs that use it
  sudo cz-vault passwd [--container <path>]                # Old and new passphrase on stdin
  sudo cz-vault set-wipe-pin [--container <path>]          # Vault passphrase and wipe PIN on stdin
  sudo cz-vault clear-wipe-pin [--container <path>]        # Removes the opt-in wipe PIN verifier
  sudo cz-vault set-container <path>                       # Persist external container path override
  sudo cz-vault clear-container                            # Reset container path back to internal default
  sudo cz-vault reset --delete-data [--container <path>]   # DELETE on stdin. Deletes the vault and files

On a terminal, each one asks for what it reads. Exit status: 0 done, 1 refused or
failed, 3 wrong passphrase, 64 wrong usage.
";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Command {
    Help,
    Status { json: bool },
    Init { size_mb: u64 },
    Open { adopt: bool },
    AdoptLoot,
    Lock { force: bool },
    Passwd,
    SetWipePin,
    ClearWipePin,
    SetContainer { path: OsString },
    ClearContainer,
    Reset,
}

fn parse(args: &[OsString]) -> Option<(Command, Option<OsString>)> {
    if matches!(args, [only] if only == "-h" || only == "--help") {
        return Some((Command::Help, None));
    }
    let mut container: Option<OsString> = None;
    let mut rest = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = if arg == "--container" {
            args.next()?.clone()
        } else if let Some(value) = after(arg, "--container=") {
            value
        } else {
            rest.push(arg);
            continue;
        };
        if value.is_empty() || container.replace(value).is_some() {
            return None;
        }
    }
    let words: Vec<_> = rest.iter().map(|a| a.to_str().unwrap_or("\0")).collect();
    let command = match (words.as_slice(), &container) {
        (["status"], _) => Command::Status { json: false },
        (["status", "--json"], _) => Command::Status { json: true },
        (["init", "--size-mb", size], _) => Command::Init {
            size_mb: parse_size(size)?,
        },
        (["open" | "unlock"], _) => Command::Open { adopt: true },
        (["open" | "unlock", "--no-adopt-loot"], _) => Command::Open { adopt: false },
        (["adopt-loot"], _) => Command::AdoptLoot,
        (["lock"], _) => Command::Lock { force: false },
        (["lock", "--force"], _) => Command::Lock { force: true },
        (["passwd"], _) => Command::Passwd,
        (["set-wipe-pin"], _) => Command::SetWipePin,
        (["clear-wipe-pin"], _) => Command::ClearWipePin,
        (["set-container", _], None) => Command::SetContainer {
            path: rest[1].clone(),
        },
        (["set-container"], Some(_)) => Command::SetContainer {
            path: container.take()?,
        },
        (["clear-container"], None) => Command::ClearContainer,
        (["reset", "--delete-data"], _) => Command::Reset,
        _ => return None,
    };
    Some((command, container))
}

fn after(arg: &OsStr, prefix: &str) -> Option<OsString> {
    use std::os::unix::ffi::OsStrExt;
    let rest = arg.as_bytes().strip_prefix(prefix.as_bytes())?;
    Some(OsStr::from_bytes(rest).to_owned())
}

fn parse_size(text: &str) -> Option<u64> {
    let fine = (1..=5).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    fine.then(|| text.parse().ok())?
}

fn exclusive(env: &Env) -> Result<OwnedFd> {
    exclusive_within(env, Duration::from_secs(5))
}

fn exclusive_within(env: &Env, wait: Duration) -> Result<OwnedFd> {
    let file = sys::open(&env.lock_file()?, libc::O_RDWR | libc::O_CREAT, 0o600)?;
    let until = Instant::now() + wait;
    loop {
        // SAFETY: an open descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        match std::io::Error::last_os_error() {
            e if e.kind() == std::io::ErrorKind::Interrupted => {}
            e if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e.into()),
            _ if Instant::now() >= until => return refused("another vault command is running"),
            _ => {}
        }
        signals::pause(Duration::from_millis(50))?;
    }
}

fn unguarded<T>(
    guard: &mut dyn FnMut(bool) -> Result<()>,
    work: impl FnOnce() -> Result<T>,
) -> Result<T> {
    guard(false)?;
    let done = work();
    signals::uninterrupted(|| guard(true))?;
    done
}

/// Mounts the vault over `~/captures`, and moves in what was still in the folder under it.
fn publish(env: &Env, under: RawFd, vault: RawFd, done: &mut Copied) -> Result<()> {
    mounts::require_under(env, under)?;
    sys::fchown(vault, 0, 0)?;
    sys::fchmod(vault, 0o700)?;
    mounts::mount_on(under)?;
    if !sys::list(under)?.is_empty() || sys::fstat(under)?.uid != 0 {
        let mut guard = |on| {
            sys::set_immutable(under, on)?;
            if on {
                sys::fsync(under)?;
            }
            Ok(())
        };
        unguarded(&mut guard, || {
            sys::fchown(under, 0, 0)?;
            sys::fchmod(under, 0o500)?;
            migrate::absorb(env, under, vault, done)
        })?;
    }
    let (uid, gid) = owner();
    sys::fchmod(vault, 0o755)?;
    sys::fchown(vault, uid, gid)?;
    sys::fsync(vault)
}

/// `true` when the key was the wipe PIN, and everything is gone.
fn open_vault(env: &Env, key: &Secret, container: &Container) -> Result<bool> {
    if wipe::matches_pin(env, container, key) {
        wipe::wipe(env, container)?;
        return Ok(true);
    }
    container.check_file(&container.missing())?;
    if !sys::is_root() && env.userland() {
        try_key(env, "cannot open the vault", key, container)?;
        return Ok(false);
    }
    if mounts::mounts_of(mounts::mapping())?.contains(&env.target()) {
        return Ok(false);
    }
    mounts::lock(env, Lock::Force, None)?;
    // A stop during `attach` ends it with the vault mapped, so this needs the cleanup too.
    let done = (|| {
        mounts::attach(env, &container.path, key)?;
        let check = process::run(env, &["e2fsck", "-p", mounts::MAPPER], &[])?;
        if !matches!(check.code, 0 | 1) {
            return refused("the vault filesystem needs repair");
        }
        let under = mounts::open_captures(env)?;
        mounts::require_under(env, under.as_raw_fd())?;
        sys::set_immutable(under.as_raw_fd(), true)?;
        mounts::staged(|vault| publish(env, under.as_raw_fd(), vault, &mut Copied::new()))
    })();
    if done.is_err() {
        signals::uninterrupted(|| mounts::lock(env, Lock::Force, None))?;
    }
    done.map(|()| false)
}

fn try_key(env: &Env, what: &str, key: &Secret, container: &Container) -> Result<()> {
    #[rustfmt::skip]
    let args = ["luksOpen", "--test-passphrase", "--type", "luks2", "--key-file", "-", &container.path];
    mounts::unlocks(env, what, &args, &[key])
}

fn check_size(env: &Env, size_mb: u64, free: u64, used: u64, keep_free: u64) -> Result<()> {
    if !(MIN_MB..=MAX_MB).contains(&size_mb) {
        return refused(format!("the size is {MIN_MB} to {MAX_MB} MiB"));
    }
    if free < size_mb * MIB + keep_free {
        let (keep, fits) = (keep_free / MIB, free.saturating_sub(keep_free) / MIB);
        return refused(format!(
            "not enough space: {keep} MiB stays free, so {fits} MiB fits"
        ));
    }
    if used > (size_mb * MIB - LUKS_HEADER) * 9 / 10 {
        let (target, used) = (env.target(), used / MIB);
        return refused(format!(
            "{} has {used} MiB. Choose a larger vault",
            target.display()
        ));
    }
    Ok(())
}

fn init(env: &Env, size_mb: u64, key: &Secret, cli: Option<&OsStr>) -> Result<()> {
    check_new(key)?;
    let container = Container {
        path: match cli {
            Some(raw) => config::check_container(env, raw)?,
            None => IMAGE.into(),
        },
        explicit: cli.is_some(),
    };
    let external = container.external();
    let new = if external {
        format!("{}.new", container.path)
    } else {
        NEW_IMAGE.into()
    };
    let image = Path::new(&container.path);
    if sys::lstat(image).is_ok() {
        return refused("there is a vault already");
    }
    if mounts::mapping().is_some() {
        return refused("a vault is still open");
    }
    let folder = image.parent().unwrap_or(Path::new("/"));
    if external && !folder.is_dir() {
        return refused(format!(
            "container directory does not exist (check USB mount): {}",
            folder.display()
        ));
    }
    config::make_dirs(Path::new(VAULT_DIR), 0o755)?;
    sys::unlink_if_there(Path::new(&new))?;
    let under = mounts::open_captures(env)?;
    let mut guarded = false;
    let done = build(
        env,
        size_mb,
        key,
        &container,
        &new,
        under.as_raw_fd(),
        &mut guarded,
    );
    if done.is_err() {
        let undo = || undo_init(env, &container, &new, under.as_raw_fd(), guarded);
        signals::uninterrupted(undo)?;
    }
    done
}

/// A vault that has its name stays. `open` then goes on with the move.
fn undo_init(
    env: &Env,
    container: &Container,
    new: &str,
    under: RawFd,
    guarded: bool,
) -> Result<()> {
    let locked = mounts::lock(env, Lock::Force, None);
    if !container.exists() {
        if guarded {
            sys::set_immutable(under, false)?;
        }
        if mounts::mapping().is_none() {
            sys::unlink_if_there(Path::new(new))?;
        }
    }
    locked
}

fn build(
    env: &Env,
    size_mb: u64,
    key: &Secret,
    container: &Container,
    new: &str,
    under: RawFd,
    guarded: &mut bool,
) -> Result<()> {
    let target = env.target();
    let external = container.external();
    let folder = Path::new(&container.path)
        .parent()
        .unwrap_or(Path::new("/"));
    mounts::require_under(env, under)?;
    migrate::adopt_scans(env, under)?;
    let keep_free = if external { 0 } else { KEEP_FREE };
    let (free, used) = (sys::space(folder)?.free, migrate::size_of_tree(under)?);
    check_size(env, size_mb, free, used, keep_free)?;
    let busy = mounts::users_under(&target);
    if !busy.is_empty() {
        let (busy, target) = (mounts::joined(busy), target.display());
        return refused(format!(
            "{busy} has a file open in {target}. Close it first"
        ));
    }

    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
    let file = sys::open(Path::new(new), flags, 0o600)?;
    sys::allocate(file.as_raw_fd(), size_mb * MIB)?;
    sys::fsync(file.as_raw_fd())?;
    drop(file);
    let mut format = vec!["cryptsetup", "luksFormat", "-q", "--type", "luks2"];
    format.extend(CIPHER.iter().chain(&KDF));
    format.extend(["--key-file", "-", new]);
    process::run(env, &format, &[key])?.checked("cannot create the vault")?;
    mounts::attach(env, new, key)?;
    let (uid, gid) = owner();
    let options = format!("nodiscard,root_owner={uid}:{gid}");
    #[rustfmt::skip]
    let mkfs = [
        "mkfs.ext4", "-q", "-m", "0", "-b", "4096", "-L", "cz-vault", "-E", &options, mounts::MAPPER,
    ];
    process::run(env, &mkfs, &[])?.checked("cannot format the vault")?;

    mounts::staged(|vault| {
        sys::rmdir_at(vault, c"lost+found")?;
        mounts::require_under(env, under)?;
        let mut done = Copied::new();
        migrate::copy_in(env, under, vault, &mut done)?;
        sys::syncfs(vault)?;
        *guarded = true;
        sys::set_immutable(under, true)?;
        mounts::require_under(env, under)?;
        if !mounts::users_under(&target).is_empty() {
            return refused(format!("close files in {} first", target.display()));
        }
        std::fs::rename(new, &container.path).map_err(on(Path::new(new)))?;
        sys::fsync(sys::folder(folder)?.as_raw_fd())?;
        if external {
            config::save_container(env, OsStr::new(&container.path))?;
        } else {
            config::forget_container(env)?;
        }
        publish(env, under, vault, &mut done)
    })
}

fn passwd(env: &Env, old: &Secret, new: &Secret, cli: Option<&OsStr>) -> Result<()> {
    check_new(new)?;
    let container = Container::resolve(env, cli)?;
    container.check_file(&container.missing())?;
    if wipe::matches_pin(env, &container, new) {
        return refused("new passphrase must not equal the emergency wipe PIN");
    }
    let mut args = vec!["luksChangeKey", "-q"];
    args.extend(KDF);
    args.extend(["--key-file", "-", &container.path]);
    mounts::unlocks(env, "the passphrase did not change", &args, &[old, new])
}

fn set_wipe_pin(env: &Env, key: &Secret, pin: &Secret, cli: Option<&OsStr>) -> Result<()> {
    let container = Container::resolve(env, cli)?;
    container.check_file(&container.missing())?;
    try_key(env, "cannot verify the vault passphrase", key, &container)?;
    wipe::check_pin(key, pin)?;
    wipe::store_pin(env, &container, pin)
}

fn reset(env: &Env, cli: Option<&OsStr>) -> Result<()> {
    let container = Container::resolve(env, cli)?;
    mounts::lock(env, Lock::Force, Some(&container))?;
    let captures = mounts::open_captures(env)?;
    let fd = captures.as_raw_fd();
    mounts::require_under(env, fd)?;
    if container.exists() {
        container.check_file("no vault")?;
        process::run(
            env,
            &["cryptsetup", "luksErase", "-q", &container.path],
            &[],
        )?
        .checked("cannot erase the vault")?;
        std::fs::remove_file(&container.path).map_err(on(Path::new(&container.path)))?;
    }
    wipe::clear_pin(env, &container);
    if cli.is_none() || config::saved_container(env)?.as_ref() == Some(&container.path) {
        config::forget_container(env)?;
    }
    sys::unlink_if_there(Path::new(NEW_IMAGE))?;
    let _ = std::fs::remove_dir(VAULT_DIR);
    sys::set_immutable(fd, false)?;
    let (uid, gid) = owner();
    sys::fchown(fd, uid, gid)?;
    sys::fchmod(fd, 0o755)?;
    sys::fsync(fd)
}

/// A reader that has gone must not fail a command that is done.
fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

fn confirmed() -> Result<bool> {
    if on_a_terminal() {
        say("This deletes the vault and every file in it. Type DELETE to go on.");
    }
    let mut line = Vec::new();
    while line.len() < 16 {
        let mut byte = [0];
        signals::wait_readable(0)?;
        if sys::read(0, &mut byte)? == 0 {
            break;
        }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    Ok(line.trim_ascii() == b"DELETE")
}

fn change(env: &Env, command: Command, cli: Option<&OsStr>) -> Result<()> {
    match command {
        Command::Init { size_mb } => {
            let [key] = read_secrets(["New vault passphrase"])?;
            if on_a_terminal() && read_secrets(["Again"])?[0].bytes() != key.bytes() {
                return refused("they did not match");
            }
            let _lock = exclusive(env)?;
            init(env, size_mb, &key, cli)?;
            say(&format!(
                "Vault created. {} is encrypted.",
                env.target().display()
            ));
        }
        Command::Open { adopt } => {
            let container = Container::resolve(env, cli)?;
            if !container.exists() && !wipe::pin_is_set(env, &container) {
                return refused(container.missing());
            }
            let [key] = read_secrets(["Vault passphrase"])?;
            let _lock = exclusive(env)?;
            // `set-container` can run while the prompt waits.
            let container = Container::resolve(env, cli)?;
            if open_vault(env, &key, &container)? {
                return Ok(());
            }
            drop(key);
            say("Vault open.");
            if adopt {
                adopt::adopt_after_open(env)
                    .iter()
                    .for_each(|line| say(line));
            }
        }
        Command::AdoptLoot => {
            Container::resolve(env, cli)?;
            let lock = exclusive(env)?;
            let lines = adopt::adopt(env)?;
            drop(lock);
            if lines.is_empty() {
                say("No RAM captures to move.");
            }
            lines.iter().for_each(|line| say(line));
        }
        Command::Lock { force } => {
            let container = Container::resolve(env, cli)?;
            let _lock = exclusive(env)?;
            let how = if force { Lock::Force } else { Lock::Ask };
            mounts::lock(env, how, Some(&container))?;
            say("Vault locked.");
        }
        Command::Passwd => {
            let [old, new] = read_secrets(["Vault passphrase", "New vault passphrase"])?;
            let _lock = exclusive(env)?;
            passwd(env, &old, &new, cli)?;
            say("Vault passphrase changed.");
        }
        Command::SetWipePin => {
            let [key, pin] = read_secrets(["Vault passphrase", "Emergency wipe PIN"])?;
            let again = "Emergency wipe PIN again";
            if on_a_terminal() && read_secrets([again])?[0].bytes() != pin.bytes() {
                return refused("they did not match");
            }
            let _lock = exclusive(env)?;
            set_wipe_pin(env, &key, &pin, cli)?;
            say("Emergency wipe PIN set.");
        }
        Command::ClearWipePin => {
            let container = Container::resolve(env, cli)?;
            let _lock = exclusive(env)?;
            wipe::clear_pin(env, &container);
            say("Emergency wipe PIN cleared.");
        }
        Command::SetContainer { path } => {
            let _lock = exclusive(env)?;
            let saved = config::save_container(env, &path)?;
            say(&format!("Vault container set to {saved}."));
        }
        Command::ClearContainer => {
            let _lock = exclusive(env)?;
            config::forget_container(env)?;
            say(&format!("Vault container reset to {IMAGE}."));
        }
        Command::Reset => {
            if !confirmed()? {
                return refused("not confirmed. Nothing was deleted");
            }
            let _lock = exclusive(env)?;
            reset(env, cli)?;
            say(&format!(
                "Vault deleted. {} is a normal folder.",
                env.target().display()
            ));
        }
        Command::Help | Command::Status { .. } => unreachable!("`answer` has done these"),
    }
    Ok(())
}

fn answer(args: &[OsString]) -> Result<u8> {
    let Some((command, container)) = parse(args) else {
        let _ = std::io::stderr().write_all(USAGE.as_bytes());
        return Ok(WRONG_USAGE);
    };
    let (env, cli) = (Env::from_process(), container.as_deref());
    match command {
        Command::Help => {
            say(USAGE.trim_end());
            return Ok(0);
        }
        Command::Status { json } => {
            let now = status::Status::now(&env, Container::resolve(&env, cli)?)?;
            say(if json { now.json() } else { now.text() }.trim_end());
            return Ok(0);
        }
        _ => {}
    }
    if !sys::is_root() && !env.userland() {
        return refused("run this as root");
    }
    // SAFETY: plain value.
    unsafe { libc::umask(0o022) };
    signals::install()?;
    // The folder of the caller can be in the vault.
    std::env::set_current_dir("/")?;
    let needs_cryptsetup = !matches!(
        command,
        Command::Lock { .. }
            | Command::ClearWipePin
            | Command::SetContainer { .. }
            | Command::ClearContainer
            | Command::AdoptLoot
    );
    if needs_cryptsetup && !Path::new("/usr/sbin/cryptsetup").exists() {
        return refused("cryptsetup is missing: sudo apt install cryptsetup-bin");
    }
    change(&env, command, cli)?;
    Ok(0)
}

/// `args` are the ones after the name of the command.
pub fn run<S: Into<OsString>>(args: impl IntoIterator<Item = S>) -> ExitCode {
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let code = answer(&args).unwrap_or_else(|why: Error| {
        let _ = writeln!(std::io::stderr(), "cz-vault: {why}");
        why.code()
    });
    ExitCode::from(code)
}

#[cfg(test)]
mod testing {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A folder that goes with the test. It is under `target`, because the container of a
    /// vault may not be in `/var/tmp`, and a RAM disk can have other leases.
    pub struct Temp(PathBuf);

    impl Temp {
        pub fn new(name: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let exe = std::env::current_exe().unwrap();
            let base = exe.parent().unwrap().join("vault-tests");
            let path = base.join(format!("{name}-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn path(&self, name: &str) -> PathBuf {
            if name.is_empty() {
                self.0.clone()
            } else {
                self.0.join(name)
            }
        }

        pub fn dir(&self, name: &str) -> PathBuf {
            let path = self.path(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    use super::testing::Temp;
    use super::*;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn every_command_of_the_help_is_taken() {
        let command = |words: &[&str]| parse(&args(words)).map(|(command, _)| command);
        for (words, want) in [
            (&["--help"][..], Command::Help),
            (&["-h"], Command::Help),
            (&["status"], Command::Status { json: false }),
            (&["status", "--json"], Command::Status { json: true }),
            (
                &["init", "--size-mb", "512"],
                Command::Init { size_mb: 512 },
            ),
            (
                &["init", "--size-mb", "00064"],
                Command::Init { size_mb: 64 },
            ),
            (&["open"], Command::Open { adopt: true }),
            (&["unlock"], Command::Open { adopt: true }),
            (&["open", "--no-adopt-loot"], Command::Open { adopt: false }),
            (
                &["unlock", "--no-adopt-loot"],
                Command::Open { adopt: false },
            ),
            (&["adopt-loot"], Command::AdoptLoot),
            (&["lock"], Command::Lock { force: false }),
            (&["lock", "--force"], Command::Lock { force: true }),
            (&["passwd"], Command::Passwd),
            (&["set-wipe-pin"], Command::SetWipePin),
            (&["clear-wipe-pin"], Command::ClearWipePin),
            (
                &["set-container", "/a"],
                Command::SetContainer { path: "/a".into() },
            ),
            (
                &["set-container", "--container", "/a"],
                Command::SetContainer { path: "/a".into() },
            ),
            (&["clear-container"], Command::ClearContainer),
            (&["reset", "--delete-data"], Command::Reset),
        ] {
            assert_eq!(command(words), Some(want), "{words:?}");
        }
        for words in [
            &["--container", "/a", "lock", "--force"][..],
            &["lock", "--container=/a", "--force"],
            &["lock", "--force", "--container", "/a"],
        ] {
            let want = (Command::Lock { force: true }, Some("/a".into()));
            assert_eq!(parse(&args(words)), Some(want), "{words:?}");
        }
    }

    #[test]
    fn nothing_but_exact_commands_is_taken() {
        let long = "9".repeat(5000);
        for words in [
            &[][..],
            &["lock", "--now"],
            &["open", "secret"],
            &["reset"],
            &["init"],
            &["init", "--size-mb", &long],
            &["lock", "--force;id"],
            &["open", "../../etc"],
            &["init", "--size-mb", "1e3"],
            &["init", "--size-mb", "-5"],
            &["init", "--size-mb", "+5"],
            &["init", "--size-mb", ""],
            &["init", "--size-mb", "٥٠٠"],
            &["status", "--json", "x"],
            &["passwd", "a", "b"],
            &["status", "--container"],
            &["status", "--container="],
            &["open", "--container", "/a", "--container", "/b"],
            &["set-wipe-pin", "1234"],
            &["set-container"],
            &["set-container", "/a", "--container", "/b"],
            &["clear-container", "/a"],
            &["clear-container", "--container", "/a"],
            &["lock", "--no-adopt-loot"],
            &["adopt-loot", "--no-adopt-loot"],
            &["--no-adopt-loot", "open"],
            &["adopt-loot", "/a"],
            &["--help", "status"],
            &["help"],
        ] {
            assert_eq!(parse(&args(words)), None, "{words:?}");
        }
        assert_eq!(parse(&[OsString::from_vec(vec![0xff])]), None);
    }

    #[test]
    fn key_derivation_stays_inside_the_memory_of_the_cm0() {
        let value = |key| KDF.iter().skip_while(|k| **k != key).nth(1).copied();
        let number = |key| value(key).unwrap().parse::<u32>().unwrap();
        assert_eq!(value("--pbkdf"), Some("argon2id"));
        assert!(number("--pbkdf-memory") <= 32768);
        assert!(number("--pbkdf-parallel") <= 2);
        assert!(number("--pbkdf-force-iterations") >= 4);
        assert!(!KDF.contains(&"--iter-time"));
    }

    #[test]
    fn the_size_leaves_half_a_gibibyte_free_and_fits_the_captures() {
        let env = Env::default();
        let check = |size, free, used| {
            let done = check_size(&env, size, free * MIB, used * MIB, KEEP_FREE);
            done.map_err(|e| e.to_string())
        };
        assert!(check(512, 1024, 0).is_ok());
        let full = "not enough space: 512 MiB stays free, so 512 MiB fits";
        assert_eq!(check(513, 1024, 0).unwrap_err(), full);
        assert_eq!(check(1024, 1024, 0).unwrap_err(), full);
        assert!(check(64, 100, 0).unwrap_err().ends_with("so 0 MiB fits"));
        for size in [0, 63, MAX_MB + 1] {
            assert_eq!(
                check(size, 1024, 0).unwrap_err(),
                "the size is 64 to 65536 MiB"
            );
        }
        assert!(check(256, 10240, 200).is_ok()); // not-a-panel-dimension
        let used = "/home/kali/captures has 230 MiB. Choose a larger vault";
        assert_eq!(check(256, 10240, 230).unwrap_err(), used); // not-a-panel-dimension
    }

    #[test]
    fn the_guard_is_back_after_a_failure() {
        let calls = RefCell::new(Vec::new());
        let mut guard = |on| {
            calls.borrow_mut().push(on);
            Ok(())
        };
        let failed = unguarded(&mut guard, || refused::<()>("disk error"));
        assert_eq!(failed.unwrap_err().to_string(), "disk error");
        assert_eq!(unguarded(&mut guard, || Ok(7)).unwrap(), 7);
        assert_eq!(*calls.borrow(), [false, true, false, true]);
    }

    #[test]
    fn one_command_runs_at_a_time() {
        let temp = Temp::new("exclusive");
        let env = Env::with(&[("CZ_VAULT_STATE_DIR", &temp.path("state"))]);
        let first = exclusive(&env).unwrap();
        let short = Duration::from_millis(60);
        let second = exclusive_within(&env, short).unwrap_err();
        assert_eq!(second.to_string(), "another vault command is running");
        drop(first);
        assert!(exclusive_within(&env, short).is_ok());
    }

    #[test]
    fn a_container_path_is_plain_and_absolute() {
        let temp = Temp::new("paths");
        let usb = temp.dir("usb");
        temp.dir("home/captures");
        let env = Env::with(&[("CZ_VAULT_HOME", &temp.path("home"))]);
        let real = temp.dir("real").join("vault.img");
        fs::write(&real, [0; 4096]).unwrap();
        symlink(temp.path("real"), temp.path("linked")).unwrap();
        symlink(&real, usb.join("link.img")).unwrap();
        temp.dir("usb/adir");
        fs::write(usb.join("file"), "x").unwrap();
        let usb = usb.to_str().unwrap();
        let linked = temp.path("linked/vault.img").to_str().unwrap().to_string();
        let captures = temp.path("home/captures").to_str().unwrap().to_string();
        for (path, why) in [
            ("", "invalid container path"),
            ("/a\nb", "invalid container path"),
            (&format!("/{}", "a".repeat(5000)), "invalid container path"),
            ("vault.img", "must be an absolute file path"),
            ("./vault.img", "must be an absolute file path"),
            ("../vault.img", "must be an absolute file path"),
            (&format!("{usb}/"), "must be an absolute file path"),
            ("/var/tmp/vault.img", "not allowed under /var/tmp"),
            ("/var/tmp/usb/vault.img", "not allowed under /var/tmp"),
            ("/tmp/vault.img", "cannot reside directly in /tmp"),
            ("/dev/shm/vault.img", "cannot reside directly in /dev/shm"),
            ("/proc/self/vault.img", "not allowed under /proc"),
            ("/sys/kernel/vault.img", "not allowed under /sys"),
            ("/dev/null", "not allowed under /dev"),
            (&format!("{usb}/../vault.img"), "relative traversal"),
            (&format!("{usb}/./vault.img"), "relative traversal"),
            (&format!("{usb}//vault.img"), "relative traversal"),
            (&captures, "not allowed under"),
            (&format!("{captures}/vault.img"), "not allowed under"),
            (&linked, "symlink not allowed in container path"),
            (
                &format!("{usb}/link.img"),
                "symlink not allowed in container path",
            ),
            (&format!("{usb}/adir"), "not a regular file"),
            (
                &format!("{usb}/file/vault.img"),
                "not a directory in container path",
            ),
        ] {
            let told = config::check_container(&env, OsStr::new(path)).unwrap_err();
            assert_eq!(told.code(), 1);
            assert!(told.to_string().contains(why), "{path}: {told}");
        }
        for good in [
            format!("{usb}/vault.img"),
            format!("{usb}/gone/vault.img"),
            "/dev2/x".into(),
        ] {
            assert_eq!(
                config::check_container(&env, OsStr::new(&good)).unwrap(),
                good
            );
        }
        let odd = OsString::from_vec(b"/media/\xff/vault.img".to_vec());
        assert!(config::check_container(&env, &odd).is_err());
    }

    #[test]
    fn a_saved_container_is_used_until_it_is_cleared() {
        let temp = Temp::new("saved");
        let env = Env::with(&[("CZ_VAULT_STATE_DIR", &temp.path("state"))]);
        let conf = temp.path("state/container.conf");
        let resolve = |cli: Option<&str>| Container::resolve(&env, cli.map(OsStr::new)).unwrap();
        let default = resolve(None);
        assert_eq!((default.path.as_str(), default.explicit), (IMAGE, false));
        assert_eq!(default.missing(), "no vault. Create one first");

        config::save_container(&env, OsStr::new("/media/usb/vault.img")).unwrap();
        assert_eq!(
            fs::read_to_string(&conf).unwrap(),
            "CONTAINER=/media/usb/vault.img\n"
        );
        let saved = resolve(None);
        assert_eq!(
            (saved.path.as_str(), saved.explicit),
            ("/media/usb/vault.img", true)
        );
        let gone = "backing container missing or unplugged: /media/usb/vault.img";
        assert_eq!(saved.missing(), gone);
        assert_eq!(resolve(Some("/media/x.img")).path, "/media/x.img");

        for text in ["# note\n\n CONTAINER = no\n", "relative\n", "CONTAINER=\n"] {
            fs::write(&conf, text).unwrap();
            assert!(Container::resolve(&env, None).is_err(), "{text:?}");
        }
        for text in [
            "# note\n\n  CONTAINER= \"/media/q.img\" \n",
            "'/media/q.img'\n",
        ] {
            fs::write(&conf, text.trim_matches('\'')).unwrap();
            let found = config::saved_container(&env);
            if text.starts_with('#') {
                assert_eq!(found.unwrap().as_deref(), Some("/media/q.img"));
            }
        }
        fs::write(&conf, "# only a note\n").unwrap();
        assert_eq!(config::saved_container(&env).unwrap(), None);
        config::save_container(&env, OsStr::new("/media/usb/vault.img")).unwrap();
        config::save_container(&env, OsStr::new(IMAGE)).unwrap();
        assert!(!conf.exists(), "the default needs no file");
    }

    #[test]
    fn a_wipe_pin_file_has_the_name_that_the_panel_looks_for() {
        let env = Env::default();
        let name = |container| env.wipe_pin(container).to_str().unwrap().to_string();
        assert_eq!(name(IMAGE), "/var/lib/cz-vault/wipe-pin.json");
        assert_eq!(
            name("/media/kali/USB/vault.img"),
            "/var/lib/cz-vault/wipe-pin-b98a559f07615698.json"
        );
    }

    #[test]
    fn a_test_folder_moves_every_path() {
        let home = Env::with(&[("CZ_VAULT_HOME", Path::new("/t/home//"))]);
        assert_eq!(home.target(), Path::new("/t/home/captures"));
        assert_eq!(home.adopted(), Path::new("/t/home/.cz-vault/adopted"));
        assert!(home.harness() && !home.userland());
        assert_eq!(home.runtime_dir(), None);
        assert_eq!(
            home.clone()
                .and("XDG_RUNTIME_DIR", "/run/user/1000")
                .runtime_dir(),
            None
        );
        let xdg = home.and("XDG_RUNTIME_DIR", "/t/run");
        assert_eq!(xdg.runtime_dir().as_deref(), Some(Path::new("/t/run")));

        let real = Env::default().and("CZ_VAULT_HOME", "");
        assert!(!real.harness() && !real.userland());
        assert_eq!(real.target(), Path::new("/home/kali/captures"));
        assert_eq!(real.adopted(), Path::new("/run/cz-vault-adopted"));
        assert_eq!(real.lock_file().unwrap(), Path::new("/run/cz-vault.lock"));
        assert!(real.runtime_dir().unwrap().starts_with("/run/user"));
    }

    #[test]
    fn errors_name_the_file_and_have_their_status() {
        let gone = sys::folder(Path::new("/no-such-folder")).unwrap_err();
        assert_eq!(
            gone.to_string(),
            "[Errno 2] No such file or directory: '/no-such-folder'"
        );
        assert_eq!((gone.code(), Error::Stopped.code()), (1, 1));
        assert_eq!(Error::WrongPassphrase.code(), 3);
        assert_eq!(Error::Stopped.to_string(), "stopped");
    }
}
