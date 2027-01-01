//! Asking the machine to do something to itself.
//!
//! `sysinfo` reads what the machine is; this acts on it. Rebooting, restarting a
//! service, handing the panel to another program: all of them outlive the process
//! that asked, so none of them can be an ordinary child.
//!
//! Not in `net`, which is where these started: that module is nmcli and the radios,
//! and a reboot is not a network operation. What they had in common was only the
//! helper that spawns them.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;

/// Start a command and do not wait for it.
///
/// The child is deliberately left unreaped: it outlives the call by design and
/// the process count here is bounded by how fast a person can press a key.
pub fn spawn_detached(args: &[&str]) {
    let _ = Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Only the updater needs a transient unit to survive restarting its own service.
/// This general script runner is deliberately outside the CZ passwordless rules.
pub fn spawn_transient(script: &str) -> Receiver<String> {
    spawn_admin(&["/usr/bin/systemd-run", "--collect", "--no-block", "sh", "-c", script])
}

/// Queue an operation and report a refusal without blocking the panel.
fn spawn_admin(args: &[&str]) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let mut args = args.to_vec();
    if unsafe { libc::geteuid() } != 0 {
        args.splice(..0, ["/usr/bin/sudo", "-n"]);
    }
    let child = Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            crate::logline!("system         cannot run {}: {e}", args[0]);
            let _ = tx.send(format!("cannot run {}", args[0]));
            return rx;
        }
    };
    thread::spawn(move || {
        let mut said = String::new();
        if let Some(mut err) = child.stderr.take() {
            use std::io::Read;
            let _ = err.read_to_string(&mut said);
        }
        let reason = match child.wait() {
            Ok(status) if status.success() => return,
            Ok(status) => {
                let said = said.lines().next().unwrap_or("no reason given").to_string();
                crate::logline!("system         refused ({status}): {said}");
                said
            }
            Err(e) => {
                crate::logline!("system         {e}");
                e.to_string()
            }
        };
        let _ = tx.send(reason);
    });
    rx
}

pub fn power(off: bool) -> Receiver<String> {
    use crate::admin::Action;
    if off {
        leave(Action::Shutdown, &["/usr/bin/systemctl", "poweroff"])
    } else {
        leave(Action::Reboot, &["/usr/bin/systemctl", "reboot"])
    }
}

/// Wait on a worker so the panel can answer sudo and show a refusal.
fn leave(action: crate::admin::Action, args: &'static [&str]) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        if let Err(why) = crate::admin::run(action, args, |_| {}) {
            let _ = tx.send(why);
        }
    });
    rx
}

/// Comes with a card that the installer set up for two systems. It selects the other one and
/// restarts.
const BOOT_STOCK: &str = "/usr/bin/cz-boot-stock";

pub fn reboot_to_stock_os() -> Receiver<String> {
    leave(crate::admin::Action::StockOs, &[BOOT_STOCK])
}

/// The card has M5's system next to Kali, and the boot files of both are whole. The installer
/// makes that layout, so it stays the same while this runs.
pub fn has_stock_os() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| is_dual_boot(Path::new("/"), crate::xdg::cz_bin("cz-boot-config")))
}

fn is_dual_boot(root: &Path, resolver: Option<std::path::PathBuf>) -> bool {
    let needed =
        [BOOT_STOCK, "/boot/firmware/kali-dualboot.state", "/boot/firmware/config.stock.txt"];
    if !needed.iter().all(|file| root.join(&file[1..]).is_file()) {
        return false;
    }
    let Some(resolver) = resolver else { return false };
    Command::new(resolver)
        .arg("--resolve")
        .arg(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && out.stdout.split(|b| *b == b'\n').any(|l| l == b"mode\tdualboot")
        })
}

/// Run a command as root (`sudo -n` when not already uid 0) and return stdout on success.
pub fn sudo_stdout(args: &[&str]) -> Option<String> {
    let mut cmd = if unsafe { libc::geteuid() } == 0 {
        let mut c = Command::new(args[0]);
        c.args(&args[1..]);
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").args(args);
        c
    };
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// One write to a sysfs attribute that udev opened to one of our groups.
pub fn write_attr(path: &Path, value: &str) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new().write(true).open(path)?.write_all(value.as_bytes())
}

/// One sysfs write, through sudo: the nodes are root's and czctl runs as user.
pub fn write_sysfs(path: &Path, value: &str) -> Result<(), String> {
    let path = path.to_string_lossy();
    let mut cmd = if unsafe { libc::geteuid() } == 0 {
        let mut c = Command::new("sh");
        c.args(["-c", "echo \"$1\" > \"$2\"", "sh", value, &path]);
        c
    } else {
        let mut c = Command::new("sudo");
        c.args(["-n", "sh", "-c", "echo \"$1\" > \"$2\"", "sh", value, &path]);
        c
    };
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("{path}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{path}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_stock_os_needs_its_files_and_a_whole_boot_layout() {
        let root = std::env::temp_dir().join(format!("cz-stock-os-{}", std::process::id()));
        let boot = root.join("boot/firmware");
        std::fs::create_dir_all(&boot).unwrap();
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        let resolver = root.join("resolver");
        let says = |script: &str| {
            std::fs::write(&resolver, format!("#!/bin/sh\ntouch \"$2/asked\"\n{script}\n"))
                .unwrap();
            std::fs::set_permissions(&resolver, std::fs::Permissions::from_mode(0o755)).unwrap();
            is_dual_boot(&root, Some(resolver.clone()))
        };
        let dual = "printf 'mode\\tdualboot\\nactive_os\\tkali\\n'";

        let files = [
            root.join("usr/bin/cz-boot-stock"),
            boot.join("kali-dualboot.state"),
            boot.join("config.stock.txt"),
        ];
        for file in &files {
            assert!(!says(dual), "{} is missing", file.display());
            std::fs::write(file, "DUALBOOT=1\n").unwrap();
        }
        assert!(!root.join("asked").exists(), "a card with only Kali starts no program");

        assert!(says(dual));
        assert!(!says("printf 'mode\\tstandalone\\n'"));
        assert!(!says(&format!("{dual}\nexit 1")), "the layout is broken");
        assert!(!is_dual_boot(&root, None));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
