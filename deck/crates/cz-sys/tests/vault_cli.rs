//! Runs `cz-vault` the way the panel and a terminal do, on a real LUKS2 file.
//!
//! The life of a mounted vault needs root, and a computer whose own vault is not open. Build
//! with `--no-run`, then start the test program with `sudo <program> --ignored`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const CRYPTSETUP: &str = "/usr/sbin/cryptsetup";
const KEY: &str = "correct-horse-88\n";
const PIN: &str = "wipe-9911\n";
const MIB: u64 = 1 << 20;

fn no_cryptsetup() -> bool {
    let missing = !Path::new(CRYPTSETUP).exists();
    if missing {
        eprintln!("skipped: needs cryptsetup-bin");
    }
    missing
}

fn helper() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cz-sys"));
    cmd.arg0("cz-vault");
    cmd.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
    cmd
}

/// A home folder, a USB drive and hooks of its own. Nothing of the computer is used.
struct Rig {
    root: PathBuf,
    container: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let root = root.join(format!("vault-{name}-{}-{n}", std::process::id()));
        for dir in ["home/captures", "tmp", "runtime", "usb"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for hook in ["stealth", "reboot"] {
            let path = root.join(hook);
            let log = root.join("events").display().to_string();
            fs::write(&path, format!("#!/bin/sh\necho \"{hook}:$*\" >> '{log}'\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let container = root.join("usb/vault.img");
        Self { root, container }
    }

    fn with_container(name: &str) -> Self {
        let rig = Self::new(name);
        File::create(&rig.container)
            .unwrap()
            .set_len(16 * MIB + 4 * MIB)
            .unwrap();
        let mut cmd = Command::new(CRYPTSETUP);
        cmd.args(["luksFormat", "-q", "--type", "luks2", "--pbkdf", "pbkdf2"])
            .args(["--pbkdf-force-iterations", "1000", "--key-file", "-"])
            .arg(&rig.container);
        assert!(output(&mut cmd, KEY.trim_end()).status.success());
        rig
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        path
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = helper();
        cmd.args(args)
            .env("CZ_VAULT_HOME", self.path("home"))
            .env("CZ_VAULT_TMP", self.path("tmp"))
            .env("CZ_VAULT_RUNTIME_DIR", self.path("runtime"))
            .env("CZ_VAULT_STEALTH_CMD", self.path("stealth"))
            .env("CZ_VAULT_REBOOT_STOCK_CMD", self.path("reboot"));
        cmd
    }

    fn run(&self, args: &[&str], stdin: &str) -> (i32, String, String) {
        told(output(&mut self.command(args), stdin))
    }

    fn vault(&self, args: &[&str], stdin: &str) -> (i32, String, String) {
        let container = self.container.to_str().unwrap();
        self.run(&[args, &["--container", container]].concat(), stdin)
    }

    fn events(&self) -> String {
        fs::read_to_string(self.path("events")).unwrap_or_default()
    }

    fn keyslots(&self) -> usize {
        let dump = Command::new(CRYPTSETUP)
            .arg("luksDump")
            .arg(&self.container)
            .output();
        let dump = String::from_utf8(dump.unwrap().stdout).unwrap();
        dump.lines()
            .filter(|l| l.starts_with("  ") && l.ends_with(": luks2"))
            .count()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn output(cmd: &mut Command, stdin: &str) -> Output {
    let cmd = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    // A command that refuses first does not read it.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

fn told(out: Output) -> (i32, String, String) {
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        out.status.code().unwrap_or(-1),
        text(out.stdout),
        text(out.stderr),
    )
}

fn done(line: &str) -> (i32, String, String) {
    (0, format!("{line}\n"), String::new())
}

fn refused(line: &str) -> (i32, String, String) {
    (1, String::new(), format!("cz-vault: {line}\n"))
}

fn wrong_passphrase() -> (i32, String, String) {
    (3, String::new(), "cz-vault: wrong passphrase\n".into())
}

#[test]
fn help_and_wrong_usage() {
    let (code, help, err) = told(output(helper().arg("--help"), ""));
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(help.starts_with("cz-vault - Keep ~/captures in an encrypted LUKS2 file"));
    assert!(help.ends_with("failed, 3 wrong passphrase, 64 wrong usage.\n"));
    for args in [
        &[][..],
        &["lock", "--now"],
        &["open", "secret"],
        &["--container", "/a"],
    ] {
        assert_eq!(
            told(output(helper().args(args), "")),
            (64, String::new(), help.clone())
        );
    }
}

#[test]
fn changes_need_root() {
    // SAFETY: always succeeds.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    for args in [
        &["open"][..],
        &["unlock", "--no-adopt-loot"],
        &["adopt-loot"],
        &["lock", "--force"],
        &["passwd"],
        &["set-wipe-pin"],
        &["clear-wipe-pin"],
        &["set-container", "/media/usb/vault.img"],
        &["clear-container"],
        &["reset", "--delete-data"],
        &["init", "--size-mb", "64"],
    ] {
        assert_eq!(
            told(output(helper().args(args), "")),
            refused("run this as root"),
            "{args:?}"
        );
    }
}

#[test]
fn a_passphrase_opens_changes_and_is_refused() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::with_container("passphrase");
    assert_eq!(rig.vault(&["open"], KEY), done("Vault open."));
    assert_eq!(rig.vault(&["unlock"], KEY.trim_end()), done("Vault open."));
    assert_eq!(rig.vault(&["open"], "wrong-horse\n"), wrong_passphrase());
    assert_eq!(
        rig.vault(&["passwd"], "correct-horse-88\nshort\n"),
        refused("use 8 or more characters")
    );
    let changed = rig.vault(&["passwd"], "correct-horse-88\nnew-horse-77\n");
    assert_eq!(changed, done("Vault passphrase changed."));
    assert_eq!(rig.vault(&["open"], KEY), wrong_passphrase());
    assert_eq!(rig.vault(&["open"], "new-horse-77\n"), done("Vault open."));
}

#[test]
fn the_wipe_pin_erases_the_keys_and_the_traces() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::with_container("wipe");
    let status = || {
        (
            rig.vault(&["status"], ""),
            rig.vault(&["status", "--json"], ""),
        )
    };
    let before = status();
    let set = rig.vault(&["set-wipe-pin"], &format!("{KEY}{PIN}"));
    assert_eq!(set, done("Emergency wipe PIN set."));
    assert_eq!(status(), before, "status must not tell that there is a PIN");
    let same = "new passphrase must not equal the emergency wipe PIN";
    assert_eq!(
        rig.vault(&["passwd"], &format!("{KEY}{PIN}")),
        refused(same)
    );
    assert_eq!(rig.vault(&["open"], KEY), done("Vault open."));
    assert_eq!((rig.keyslots(), rig.events().as_str()), (1, ""));

    let traces = [
        rig.write("home/.zsh_history", b"secret"),
        rig.write("tmp/cz-pktlens/a.tmp", b"frame"),
        rig.write("runtime/cz-targets.json", b"{}"),
        rig.write("runtime/cz-loot/nfc/card.json", b"uid"),
    ];
    let start = Instant::now();
    assert_eq!(rig.vault(&["open"], PIN), (0, String::new(), String::new()));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(rig.keyslots(), 0);
    assert!(traces.iter().all(|path| !path.exists()));
    assert_eq!(rig.events(), "stealth:on\nreboot:\n");
    let gone = rig.vault(&["open"], KEY);
    assert_eq!(
        gone,
        refused("cannot open the vault: No usable keyslot is available.")
    );
    let again = rig.vault(&["open"], PIN);
    assert_eq!(again.0, 1, "the PIN went with the keys");
    assert_eq!(rig.events(), "stealth:on\nreboot:\n");
}

#[test]
fn the_wipe_pin_works_while_the_drive_of_the_vault_is_away() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::with_container("unplugged");
    let container = rig.container.to_str().unwrap();
    let saved = rig.run(&["set-container", container], "");
    assert_eq!(saved, done(&format!("Vault container set to {container}.")));
    assert_eq!(rig.run(&["set-wipe-pin"], &format!("{KEY}{PIN}")).0, 0);
    fs::rename(&rig.container, rig.path("away.img")).unwrap();
    let missing = format!("backing container missing or unplugged: {container}");
    assert_eq!(rig.run(&["open"], KEY), refused(&missing));
    assert_eq!(rig.run(&["open"], PIN), (0, String::new(), String::new()));
    assert_eq!(rig.events(), "stealth:on\nreboot:\n");
    let status = rig.run(&["status"], "").1;
    assert!(status.starts_with("Vault: missing\n"), "{status}");
}

#[test]
fn opening_moves_the_ram_captures_unless_told_not_to() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::with_container("adopt");
    let file = rig.write("runtime/cz-loot/cz-nfc/card.json", b"uid");
    assert_eq!(rig.vault(&["open"], "wrong-horse\n"), wrong_passphrase());
    assert_eq!(
        rig.vault(&["open", "--no-adopt-loot"], KEY),
        done("Vault open.")
    );
    assert!(file.exists());
    let moved = "Moved 1 RAM capture into ~/captures.";
    assert_eq!(rig.vault(&["adopt-loot"], ""), done(moved));
    assert_eq!(
        rig.vault(&["adopt-loot"], ""),
        done("No RAM captures to move.")
    );
    fs::write(&file, b"other").unwrap();
    assert_eq!(
        rig.vault(&["open"], KEY),
        done(&format!("Vault open.\n{moved}"))
    );
    assert!(!file.exists());
    for (name, data) in [("card.json", "uid"), ("card-1.json", "other")] {
        let path = rig.path("home/captures/cz-nfc").join(name);
        assert_eq!(fs::read_to_string(&path).unwrap(), data);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
    }
    assert_eq!(rig.vault(&["lock"], ""), done("Vault locked."));
    let json = rig.vault(&["status", "--json"], "").1;
    assert!(
        json.contains("\"ram_captures\": 0, \"adopted_captures\": 0}"),
        "{json}"
    );
}

#[test]
fn a_reset_needs_the_word() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::new("reset");
    fs::write(&rig.container, "x").unwrap();
    for word in ["", "yes\n", "delete\n", "DELETE all\n"] {
        let told = rig.vault(&["reset", "--delete-data"], word);
        assert_eq!(
            told,
            refused("not confirmed. Nothing was deleted"),
            "{word:?}"
        );
    }
    assert!(rig.container.exists());
}

/// The command on a terminal of its own, and the other end of that terminal.
fn on_a_terminal(cmd: &mut Command) -> (Child, File) {
    let (mut ours, mut theirs) = (-1, -1);
    // SAFETY: `openpty` fills both descriptors, and each gets one owner.
    let (ours, theirs) = unsafe {
        let null = std::ptr::null_mut();
        assert_eq!(
            libc::openpty(&mut ours, &mut theirs, null, null.cast(), null.cast()),
            0
        );
        libc::fcntl(ours, libc::F_SETFD, libc::FD_CLOEXEC);
        (File::from_raw_fd(ours), File::from_raw_fd(theirs))
    };
    cmd.stdin(theirs.try_clone().unwrap())
        .stdout(theirs.try_clone().unwrap())
        .stderr(theirs);
    // SAFETY: only async-signal-safe calls.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY, 0);
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    // The command keeps its own copies of the terminal until it is dropped.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    (child, ours)
}

fn read_until(terminal: &mut File, seen: &mut String, what: &str) {
    let mut buf = [0; 256];
    while !seen.contains(what) {
        let n = terminal.read(&mut buf).unwrap_or(0);
        assert!(n > 0, "the terminal closed after {seen:?}");
        seen.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
}

fn echoes(terminal: &File) -> bool {
    // SAFETY: an open terminal, and zeros are a valid `termios`.
    unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), &mut mode), 0);
        mode.c_lflag & libc::ECHO != 0
    }
}

#[test]
fn a_terminal_does_not_show_what_is_typed() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::with_container("terminal");
    let container = rig.container.to_str().unwrap();
    let mut cmd = rig.command(&["set-wipe-pin", "--container", container]);
    let (mut child, mut terminal) = on_a_terminal(&mut cmd);
    let mut seen = String::new();
    for (prompt, line) in [
        ("Vault passphrase: ", KEY),
        ("Emergency wipe PIN: ", PIN),
        ("Emergency wipe PIN again: ", PIN),
    ] {
        read_until(&mut terminal, &mut seen, prompt);
        assert!(!echoes(&terminal), "{prompt}");
        terminal.write_all(line.as_bytes()).unwrap();
    }
    read_until(&mut terminal, &mut seen, "Emergency wipe PIN set.");
    assert!(child.wait().unwrap().success());
    assert!(
        !seen.contains(KEY.trim_end()) && !seen.contains(PIN.trim_end()),
        "{seen}"
    );

    let (mut child, mut terminal) =
        on_a_terminal(&mut rig.command(&["open", "--container", container]));
    read_until(&mut terminal, &mut seen, "Vault passphrase: ");
    while echoes(&terminal) {
        std::thread::sleep(Duration::from_millis(5));
    }
    terminal.write_all(b"half\x03").unwrap();
    read_until(&mut terminal, &mut seen, "cz-vault: stopped");
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(echoes(&terminal), "the terminal has to work again");
    assert!(!seen.contains("half"));
}

fn stop(child: &Child) {
    // SAFETY: the child has not been waited for, so the id is its own.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
}

#[test]
fn a_stop_during_the_prompt_ends_it_quietly() {
    if no_cryptsetup() {
        return;
    }
    let rig = Rig::new("stop");
    fs::write(&rig.container, "x").unwrap();
    let container = rig.container.to_str().unwrap();
    let mut cmd = rig.command(&["open", "--container", container]);
    let cmd = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().unwrap();
    // The handler is there before the first byte is read.
    let caught = |pid: u32| {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let mask = status
            .lines()
            .find_map(|l| l.strip_prefix("SigCgt:"))
            .unwrap();
        u64::from_str_radix(mask.trim(), 16).unwrap() & (1 << (libc::SIGTERM - 1)) != 0
    };
    while !caught(child.id()) {
        std::thread::sleep(Duration::from_millis(2));
    }
    stop(&child);
    assert_eq!(told(child.wait_with_output().unwrap()), refused("stopped"));
}

fn mapped() -> bool {
    let names = fs::read_dir("/sys/class/block").unwrap().flatten();
    names
        .filter_map(|e| fs::read_to_string(e.path().join("dm/name")).ok())
        .any(|name| name.trim() == "cz_vault")
}

/// An uncapped Argon2id can take all the memory of the device.
fn is_capped(container: &Path) -> bool {
    let dump = Command::new(CRYPTSETUP)
        .arg("luksDump")
        .arg(container)
        .output()
        .unwrap();
    let dump = String::from_utf8(dump.stdout).unwrap();
    let values = |key: &str| -> Vec<String> {
        let lines = dump.lines().filter_map(|l| l.trim().strip_prefix(key));
        lines.map(|v| v.trim().to_string()).collect()
    };
    (
        values("PBKDF:"),
        values("Memory:"),
        values("Threads:"),
        values("Time cost:"),
    ) == (
        vec!["argon2id".into()],
        vec!["32768".into()],
        vec!["2".into()],
        vec!["4".into()],
    )
}

fn is_mounted(path: &Path) -> bool {
    let above = path.parent().unwrap();
    fs::metadata(path).unwrap().dev() != fs::metadata(above).unwrap().dev()
}

fn is_guarded(path: &Path) -> bool {
    let shown = Command::new("lsattr")
        .arg("-d")
        .arg(path)
        .output()
        .unwrap()
        .stdout;
    String::from_utf8(shown)
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .contains('i')
}

#[test]
#[ignore = "needs root, and no open vault"]
fn the_life_of_a_mounted_vault() {
    assert!(!mapped(), "lock the vault of this computer first");
    let had_folder = Path::new("/var/lib/cz-vault").exists();
    let rig = Rig::new("life");
    let captures = rig.path("home/captures");
    let old = rig.write("home/captures/notes/a.log", b"plain");
    let ram = rig.path("runtime/cz-loot/cz-nfc/card.json");
    let own = |path: &Path| {
        let ids = Command::new("id").args(["-u", "kali"]).output().unwrap();
        if ids.status.success() {
            let done = Command::new("chown")
                .args(["-R", "kali:kali"])
                .arg(path)
                .status();
            assert!(done.unwrap().success());
        }
    };

    assert_eq!(rig.vault(&["init", "--size-mb", "64"], KEY).0, 0);
    assert!(is_mounted(&captures) && !is_guarded(&captures));
    assert!(is_capped(&rig.container));
    assert_eq!(rig.vault(&["passwd"], &format!("{KEY}{KEY}")).0, 0);
    assert!(is_capped(&rig.container));
    assert_eq!(fs::read(&old).unwrap(), b"plain");

    let user = Command::new("sleep")
        .arg("60")
        .current_dir(&captures)
        .spawn()
        .unwrap();
    let busy = "in use by sleep. Close it, or use --force";
    assert_eq!(rig.vault(&["lock"], ""), refused(busy));
    assert_eq!(rig.vault(&["lock", "--force"], ""), done("Vault locked."));
    assert!(!user.wait_with_output().unwrap().status.success());
    assert!(!mapped() && !is_mounted(&captures) && is_guarded(&captures));
    let blocked = fs::write(captures.join("plain"), "x").unwrap_err();
    assert_eq!(
        blocked.raw_os_error(),
        Some(libc::EPERM),
        "even root cannot write there"
    );

    rig.write("runtime/cz-loot/cz-nfc/card.json", b"uid");
    own(&rig.path("runtime"));
    let moved = "Vault open.\nMoved 1 RAM capture into ~/captures.";
    assert_eq!(rig.vault(&["open"], KEY), done(moved));
    assert!(!ram.exists());
    let taken = captures.join("cz-nfc/card.json");
    assert_eq!(fs::read(&taken).unwrap(), b"uid");
    let (file, root) = (
        fs::metadata(&taken).unwrap(),
        fs::metadata(&captures).unwrap(),
    );
    assert_eq!(
        (file.mode() & 0o7777, file.uid(), file.gid()),
        (0o600, root.uid(), root.gid())
    );
    assert_eq!(rig.vault(&["lock"], ""), done("Vault locked."));

    // Whenever a stop comes, the vault is either open or closed, and can be locked.
    for wait in (0..12).map(|n| Duration::from_millis(n * 12)) {
        let mut cmd = rig.command(&["open", "--container", rig.container.to_str().unwrap()]);
        let cmd = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(KEY.as_bytes())
            .unwrap();
        std::thread::sleep(wait);
        stop(&child);
        let open = child.wait_with_output().unwrap().status.success();
        assert_eq!(
            (mapped(), is_mounted(&captures)),
            (open, open),
            "after {wait:?}"
        );
        assert_eq!(rig.vault(&["lock"], ""), done("Vault locked."));
        assert!(!mapped() && is_guarded(&captures));
    }

    assert_eq!(rig.vault(&["set-wipe-pin"], &format!("{KEY}{PIN}")).0, 0);
    assert_eq!(rig.vault(&["open"], KEY), done("Vault open."));
    assert_eq!(rig.vault(&["open"], PIN), (0, String::new(), String::new()));
    assert!(!mapped() && !is_mounted(&captures) && is_guarded(&captures));
    assert_eq!(
        (rig.keyslots(), rig.events().as_str()),
        (0, "stealth:on\nreboot:\n")
    );

    let deleted = format!("Vault deleted. {} is a normal folder.", captures.display());
    assert_eq!(
        rig.vault(&["reset", "--delete-data"], "DELETE\n"),
        done(&deleted)
    );
    assert!(!rig.container.exists() && !is_guarded(&captures));
    fs::write(captures.join("plain"), "x").unwrap();
    assert_eq!(Path::new("/var/lib/cz-vault").exists(), had_folder);
}
