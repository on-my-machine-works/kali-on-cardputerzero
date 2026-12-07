// SPDX-License-Identifier: MIT

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use crate::firmware;

pub fn strip_ansi(raw: &[u8]) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == 0x1b && i + 1 < raw.len() && raw[i + 1] == b'[' {
            i += 2;
            while i < raw.len() {
                let c = raw[i];
                i += 1;
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn data_root() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("cz-unleashed");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/share/cz-unleashed")
}

/// Resolve the version-independent profile directory (`$XDG_DATA_HOME/cz-unleashed/profile`).
/// Seamlessly migrates an existing `096e/` directory in-place to `profile/` and leaves a
/// `096e -> profile` compatibility symlink so all existing paths, user SD data, and BLE
/// bonds survive upgrades across firmware versions (`096e` -> `097e` -> ...).
pub fn resolve_profile_dir(root: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(root).map_err(|e| format!("mkdir {}: {e}", root.display()))?;
    let profile = root.join("profile");
    let legacy = root.join("096e");

    if !profile.exists() {
        if let Ok(meta) = fs::symlink_metadata(&legacy) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::rename(&legacy, &profile)
                    .map_err(|e| format!("migrate 096e -> profile: {e}"))?;
                let _ = symlink("profile", &legacy);
                if !profile.join("firmware.version").exists() {
                    if let Some(v) = firmware::read_installed_version(&profile) {
                        let _ = fs::write(profile.join("firmware.version"), format!("{v}\n"));
                    }
                }
                return Ok(profile);
            }
        }
        fs::create_dir_all(&profile).map_err(|e| format!("mkdir {}: {e}", profile.display()))?;
    }
    if fs::symlink_metadata(&legacy).is_err() {
        let _ = symlink("profile", &legacy);
    }
    Ok(profile)
}

pub fn lock_session(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|e| format!("mkdir {}: {e}", root.display()))?;
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join("session.lock"))
        .map_err(|e| format!("open session.lock: {e}"))?;
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err("Flipper Zero Unleashed is already running (close it first or manage from Key 8 Info).".to_string());
    }
    Ok(lock_file)
}

pub fn cli_check_update(profile: &Path) -> Result<(), String> {
    let installed = firmware::read_installed_version(profile)
        .unwrap_or_else(|| "not installed".to_string());
    let latest = firmware::check_latest_extra_release()?;
    println!("Installed : {installed}");
    println!(
        "Latest    : {} [tag {}] ({}, {:.1} MiB)",
        latest.version_label,
        latest.tag_name,
        latest.asset_name,
        (latest.size as f64) / (1024.0 * 1024.0)
    );
    if installed == latest.version_label {
        println!("Status    : Up to date");
    } else {
        println!("Status    : Update available (run `cz-unleashed --update` or press Key 8 -> OK in app)");
    }
    Ok(())
}

pub fn cli_run_update(
    root: &Path,
    local_pkg: Option<&Path>,
    clean_wipe: bool,
) -> Result<(), String> {
    let _lock = lock_session(root)?;
    let profile = resolve_profile_dir(root)?;
    let prev = firmware::read_installed_version(&profile);

    let (tgz_path, cleanup_after) = if let Some(p) = local_pkg {
        if !p.is_file() {
            return Err(format!("Package not found: {}", p.display()));
        }
        (p.to_path_buf(), false)
    } else {
        println!("Checking DarkFlippers/unleashed-firmware for latest Extra release...");
        let asset = firmware::check_latest_extra_release()?;
        println!(
            "Found {} ({}, {:.1} MiB)",
            asset.version_label,
            asset.asset_name,
            (asset.size as f64) / (1024.0 * 1024.0)
        );
        let part = profile.join(".download.tgz.part");
        let cancel = AtomicBool::new(false);
        let mut last_line_pct = 255u8;
        firmware::download_release_asset(&asset, &part, &cancel, |prog| {
            if prog.percent != last_line_pct && (prog.percent % 5 == 0 || prog.percent >= 55) {
                last_line_pct = prog.percent;
                println!("  [{:>3}%] {} - {}", prog.percent, prog.title, prog.detail);
            }
        })?;
        (part, true)
    };

    let mut last_u_pct = 255u8;
    let res = firmware::install_update_tgz_opts(&tgz_path, &profile, clean_wipe, |prog| {
        if prog.percent != last_u_pct && (prog.percent % 5 == 0 || prog.percent >= 99) {
            last_u_pct = prog.percent;
            println!("  [{:>3}%] {} - {}", prog.percent, prog.title, prog.detail);
        }
    });
    if cleanup_after {
        let _ = fs::remove_file(&tgz_path);
    }
    let ver = res?;
    if clean_wipe {
        println!(
            "Clean-installed Unleashed: {ver} in {} (factory-fresh flash & FAT32 SD)",
            profile.display()
        );
    } else {
        match prev {
            Some(old) if old != ver => {
                println!(
                    "Upgraded Unleashed: {old} -> {ver} (preserved /int BLE bonds & user SD files)"
                );
            }
            Some(same) => {
                println!(
                    "Reinstalled Unleashed: {same} (preserved /int BLE bonds & user SD files)"
                );
            }
            None => {
                println!("Installed Unleashed: {ver} in {}", profile.display());
            }
        }
    }
    Ok(())
}

pub fn cli_uninstall_firmware(root: &Path) -> Result<(), String> {
    let _lock = lock_session(root)?;
    let profile = resolve_profile_dir(root)?;
    let prev = firmware::read_installed_version(&profile);
    let freed = firmware::uninstall_firmware(&profile)?;
    if freed == 0 && prev.is_none() {
        println!(
            "No Unleashed firmware images are currently installed in {}.",
            profile.display()
        );
    } else {
        println!(
            "Uninstalled Unleashed ({}) from {} (freed {:.1} MiB).",
            prev.unwrap_or_else(|| "firmware".to_string()),
            profile.display(),
            (freed as f64) / (1024.0 * 1024.0)
        );
    }
    Ok(())
}

fn check_not_stopped(device: &Path) -> Result<(), String> {
    let ready = device.join("display.ready");
    let Ok(txt) = fs::read_to_string(ready) else {
        return Ok(());
    };
    let Some(pid_str) = txt.split_whitespace().next() else {
        return Ok(());
    };
    if !pid_str.chars().all(|c| c.is_ascii_digit()) {
        return Ok(());
    }
    if let Ok(status) = fs::read_to_string(format!("/proc/{pid_str}/status")) {
        for ln in status.lines() {
            if ln.starts_with("State:") && (ln.contains("\tT") || ln.contains(" T ")) {
                return Err(
                    "Unleashed is currently paused or backgrounded; bring it to the front first."
                        .to_string(),
                );
            }
        }
    }
    Ok(())
}

pub fn run_hmp(device: &Path, cmd: &str) -> Result<String, String> {
    let mon_path = device.join("monitor.sock");
    if !mon_path.exists() {
        return Err(format!(
            "Unleashed monitor socket not found at {} (is Unleashed running?)",
            mon_path.display()
        ));
    }
    check_not_stopped(device)?;
    let mut s = UnixStream::connect(&mon_path)
        .map_err(|e| format!("connect {}: {e}", mon_path.display()))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));

    let mut banner = Vec::new();
    let mut chunk = [0u8; 4096];
    while !banner.windows(6).any(|w| w == b"(qemu)") {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => banner.extend_from_slice(&chunk[..n]),
        }
    }
    s.write_all(format!("{cmd}\n").as_bytes())
        .map_err(|e| format!("write monitor: {e}"))?;

    let mut reply = Vec::new();
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                reply.extend_from_slice(&chunk[..n]);
                let trimmed = strip_ansi(&reply);
                if trimmed.trim_end().ends_with("(qemu)") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let clean = strip_ansi(&reply).replace('\r', "");
    let cmd_trim = cmd.trim();
    let lines: Vec<&str> = clean
        .lines()
        .filter(|ln| !ln.starts_with("(qemu)") && !ln.trim_end().ends_with(cmd_trim))
        .collect();
    Ok(lines.join("\n").trim().to_string())
}

fn read_until_cli_prompt(s: &mut UnixStream, timeout: Duration) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut sent_nudge = false;
    let mut chunk = [0u8; 4096];
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let _ = s.set_read_timeout(Some(rem.min(Duration::from_millis(800))));
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if strip_ansi(&buf).trim_end().ends_with(">:") {
                    break;
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                if !sent_nudge {
                    let _ = s.write_all(b"\r\n");
                    sent_nudge = true;
                }
            }
            Err(_) => break,
        }
    }
    buf
}

pub fn run_cli(device: &Path, commands: &[String]) -> Result<(), String> {
    let usb_path = device.join("usb.sock");
    let mon_path = device.join("monitor.sock");
    let want_path = device.join("usb.want");
    if !usb_path.exists() || !mon_path.exists() {
        return Err(format!("Unleashed is not running in {}", device.display()));
    }
    if commands.is_empty() {
        return Err("Usage: cz-unleashed --cli COMMAND [COMMAND ...]".to_string());
    }

    let created_want = !want_path.exists();
    struct WantGuard<'a> {
        path: &'a Path,
        active: bool,
    }
    impl Drop for WantGuard<'_> {
        fn drop(&mut self) {
            if self.active {
                let _ = fs::remove_file(self.path);
            }
        }
    }
    let _guard = WantGuard {
        path: &want_path,
        active: created_want,
    };
    fs::write(&want_path, format!("{}\n", unsafe { libc::getpid() }))
        .map_err(|e| format!("write usb.want: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(6);
    let mut dev_state = String::new();
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(st) = run_hmp(device, "qom-get /machine/soc/usb device") {
            dev_state = st;
            if dev_state.contains("CDC ACM") {
                ready = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(150));
    }
    if !ready {
        return Err(format!("USB CDC ACM did not enumerate (device={dev_state:?})"));
    }

    let mut s = UnixStream::connect(&usb_path)
        .map_err(|e| format!("connect {}: {e}", usb_path.display()))?;
    let _ = s.set_write_timeout(Some(Duration::from_secs(8)));

    read_until_cli_prompt(&mut s, Duration::from_secs(6));
    for cmd in commands {
        s.write_all(format!("{cmd}\r\n").as_bytes())
            .map_err(|e| format!("send CLI command: {e}"))?;
        let raw = strip_ansi(&read_until_cli_prompt(&mut s, Duration::from_secs(10)));
        let text = raw.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines: Vec<&str> = text.split('\n').collect();
        if !lines.is_empty() && lines[0].trim() == cmd.trim() {
            lines.remove(0);
        }
        while let Some(last) = lines.last() {
            if last.trim().is_empty() || last.trim() == ">:" {
                lines.pop();
            } else {
                break;
            }
        }
        if !lines.is_empty() {
            println!("{}", lines.join("\n"));
        }
    }
    Ok(())
}

pub fn set_umask_077() {
    unsafe {
        libc::umask(0o077);
    }
}

pub fn clear_cloexec(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
        }
    }
}
