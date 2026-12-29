use std::env;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const STATE_DIR_NAME: &str = "cz-wardrive-mon";
const PERSISTENT_CACHE_PARENT: &str = "/var/cache";
const TARGET_UID: u32 = 1000;
const TARGET_GID: u32 = 1000;
const TARGET_HOME: &str = "/home/kali";
const LEAF: &str = "cz-wardrive";
const TMPFS_CAPTURE_MAX_BYTES: u64 = 16 * 1024 * 1024;
const DISK_CAPTURE_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// How long hcxdumptool gets to fail. It refuses an adapter within this time.
const HCX_SETTLE: Duration = Duration::from_millis(600);

#[derive(Serialize, Deserialize)]
struct MonState {
    iface: String,
    stamp: String,
    loot_dir: String,
    #[serde(default)]
    staging_dir: String,
    #[serde(default)]
    locked: bool,
    pcapng: String,
    tsv: String,
    nmea: String,
    old_managed: bool,
    hcx_pid: Option<u32>,
    nmea_pid: Option<u32>,
}

fn validate_iface(iface: &str) -> Result<(), String> {
    if iface.is_empty() || iface.len() > 15 {
        return Err(format!("invalid interface length: '{iface}'"));
    }
    if iface.starts_with('-') {
        return Err(format!("invalid interface name: '{iface}'"));
    }
    if !iface
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("invalid interface characters: '{iface}'"));
    }
    if iface == "wlan0" || iface == "lo" {
        return Err(format!("interface '{iface}' is reserved"));
    }
    for prefix in ["usb", "eth", "lan", "wg", "tun"] {
        if iface.starts_with(prefix) {
            return Err(format!("interface '{iface}' is not a USB Wi-Fi adapter"));
        }
    }
    Ok(())
}

fn validate_stamp(stamp: &str) -> Result<(), String> {
    if stamp.is_empty() || stamp.len() > 24 {
        return Err(format!("invalid stamp length: '{stamp}'"));
    }
    if !stamp
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'T' | b'Z' | b'_' | b'-'))
    {
        return Err(format!("invalid stamp characters: '{stamp}'"));
    }
    Ok(())
}

fn is_wireless_iface(iface: &str) -> bool {
    let base = Path::new("/sys/class/net").join(iface);
    base.join("wireless").exists() || base.join("phy80211").exists()
}

#[cfg(test)]
/// Token-safe parser for `cz-vault status` text so `"unlocked"` never matches `"locked"`.
fn parse_vault_status_text(txt: &str) -> Option<bool> {
    for tok in txt.split(|c: char| !c.is_ascii_alphanumeric()) {
        match tok.to_ascii_lowercase().as_str() {
            "unlocked" | "open" | "unconfigured" | "off" => return Some(false),
            "locked" => return Some(true),
            _ => {}
        }
    }
    None
}

fn vault_locked() -> bool {
    match cz_hub::vault::state() {
        cz_hub::vault::State::Off => false,
        cz_hub::vault::State::Locked => true,
        cz_hub::vault::State::Open => cz_hub::vault::check().is_err(),
    }
}

fn open_dir_nofollow(path: &Path) -> Result<File, String> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid path: {}", path.display()))?;
    // SAFETY: `c` is a NUL-terminated path string; `O_DIRECTORY | O_NOFOLLOW` rejects symlinks.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(format!(
            "open dir {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `fd` is a newly opened valid descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn verify_dir_uid(dir: &File, label: &str, expected_uid: u32) -> Result<(), String> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(dir.as_raw_fd(), &mut st) } != 0 {
        return Err(format!(
            "fstat dir {label}: {}",
            std::io::Error::last_os_error()
        ));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(format!("'{label}' is not a directory"));
    }
    if st.st_uid != expected_uid {
        return Err(format!(
            "unexpected owner uid {} on '{label}' (expected {expected_uid})",
            st.st_uid
        ));
    }
    Ok(())
}

fn open_sub_dir_nofollow(parent_fd: RawFd, name: &str, expected_uid: u32) -> Result<File, String> {
    let c = CString::new(name).map_err(|_| format!("invalid dir component '{name}'"))?;
    // SAFETY: `openat` with `O_DIRECTORY | O_NOFOLLOW` refuses symlinks.
    let fd = unsafe {
        libc::openat(
            parent_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(format!(
            "openat dir {name}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: wrap immediately so descriptor closes on every error path.
    let dir = unsafe { File::from_raw_fd(fd) };
    verify_dir_uid(&dir, name, expected_uid)?;
    Ok(dir)
}

fn open_or_create_dir_nofollow(
    parent_fd: RawFd,
    name: &str,
    mode: libc::mode_t,
    uid: u32,
    gid: u32,
) -> Result<File, String> {
    let c = CString::new(name).map_err(|_| format!("invalid dir component '{name}'"))?;
    // SAFETY: `parent_fd` is a valid open directory fd and `c` is NUL-terminated.
    let rc = unsafe { libc::mkdirat(parent_fd, c.as_ptr(), mode) };
    let created = if rc == 0 {
        true
    } else {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(format!("mkdirat {name}: {err}"));
        }
        false
    };
    // SAFETY: `openat` with `O_DIRECTORY | O_NOFOLLOW` guarantees a real directory, never a symlink.
    let fd = unsafe {
        libc::openat(
            parent_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(format!(
            "openat dir {name}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: wrap immediately so the fd closes on every error path.
    let dir = unsafe { File::from_raw_fd(fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(dir.as_raw_fd(), &mut st) } != 0 {
        return Err(format!(
            "fstat dir {name}: {}",
            std::io::Error::last_os_error()
        ));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(format!("'{name}' is not a directory"));
    }
    let expected = if created && unsafe { libc::geteuid() } == 0 {
        0
    } else {
        uid
    };
    if st.st_uid != expected && st.st_uid != uid {
        return Err(format!("unexpected owner uid {} on '{name}'", st.st_uid));
    }
    // SAFETY: operating strictly on verified open directory fd.
    unsafe {
        if libc::fchmod(dir.as_raw_fd(), mode) != 0 {
            return Err(format!(
                "fchmod dir {name}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if created && libc::geteuid() == 0 && libc::fchown(dir.as_raw_fd(), uid, gid) != 0 {
            return Err(format!(
                "fchown dir {name}: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(dir)
}

fn create_private_file_at(dir_fd: RawFd, name: &str, uid: u32, gid: u32) -> Result<(), String> {
    let c = CString::new(name).map_err(|_| format!("invalid filename '{name}'"))?;
    // SAFETY: `O_CREAT | O_EXCL | O_NOFOLLOW` refuses any pre-existing symlink or hardlink.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            c.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(format!(
            "create {name}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: wrap immediately so the fd closes on all paths.
    let file = unsafe { File::from_raw_fd(fd) };
    // SAFETY: descriptor was just created with O_CREAT|O_EXCL|O_NOFOLLOW.
    unsafe {
        if libc::fchmod(file.as_raw_fd(), 0o600) != 0 {
            return Err(format!(
                "fchmod {name}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if libc::geteuid() == 0 && libc::fchown(file.as_raw_fd(), uid, gid) != 0 {
            return Err(format!(
                "fchown {name}: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

fn publish_staged_file_at(
    staging_fd: RawFd,
    dest_fd: RawFd,
    name: &str,
    src_uid: u32,
    dst_uid: u32,
    dst_gid: u32,
    max_bytes: u64,
) -> Result<bool, String> {
    let c = CString::new(name).map_err(|_| format!("invalid filename '{name}'"))?;
    // SAFETY: `O_NOFOLLOW` refuses symlinks; `fstat` enforces single-link regular file owned by `src_uid`.
    let sfd = unsafe {
        libc::openat(
            staging_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if sfd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            return Ok(false);
        }
        return Err(format!("openat staged {name}: {err}"));
    }
    // SAFETY: wrap immediately so `sfd` closes on all paths.
    let mut src = unsafe { File::from_raw_fd(sfd) };
    let mut sst: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(src.as_raw_fd(), &mut sst) } != 0 {
        return Err(format!(
            "fstat staged {name}: {}",
            std::io::Error::last_os_error()
        ));
    }
    if (sst.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(format!("staged '{name}' is not a regular file"));
    }
    if sst.st_nlink != 1 {
        return Err(format!(
            "refusing hardlinked staged file '{name}' (nlink={})",
            sst.st_nlink
        ));
    }
    if sst.st_uid != src_uid {
        return Err(format!(
            "unexpected staged owner uid {} on '{name}'",
            sst.st_uid
        ));
    }
    if (sst.st_size as u64) > max_bytes {
        return Err(format!(
            "staged '{name}' exceeds size cap ({} > {max_bytes})",
            sst.st_size
        ));
    }

    // SAFETY: `O_CREAT | O_EXCL | O_NOFOLLOW` in UID-verified `dest_fd` prevents symlink/hardlink attacks.
    let dfd = unsafe {
        libc::openat(
            dest_fd,
            c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if dfd < 0 {
        return Err(format!(
            "publish {name}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: wrap immediately so `dfd` closes before any unlink on error.
    let mut dst = unsafe { File::from_raw_fd(dfd) };
    let stream_res = (|| -> Result<(), String> {
        let mut dst_st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(dst.as_raw_fd(), &mut dst_st) } != 0 {
            return Err(format!(
                "fstat dest {name}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if (dst_st.st_mode & libc::S_IFMT) != libc::S_IFREG || dst_st.st_nlink != 1 {
            return Err(format!("invalid destination inode for '{name}'"));
        }
        let mut buf = [0u8; 65_536];
        let mut copied = 0u64;
        loop {
            let n = match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("read staged {name}: {e}")),
            };
            copied = copied.saturating_add(n as u64);
            if copied > max_bytes {
                return Err(format!(
                    "staged '{name}' exceeded size cap ({copied} > {max_bytes})"
                ));
            }
            dst.write_all(&buf[..n])
                .map_err(|e| format!("write dest {name}: {e}"))?;
        }
        // SAFETY: operating on newly created verified regular file fd.
        unsafe {
            if libc::fchmod(dst.as_raw_fd(), 0o600) != 0 {
                return Err(format!(
                    "fchmod dest {name}: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if libc::geteuid() == 0 && libc::fchown(dst.as_raw_fd(), dst_uid, dst_gid) != 0 {
                return Err(format!(
                    "fchown dest {name}: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        dst.sync_all()
            .map_err(|e| format!("sync dest {name}: {e}"))?;
        Ok(())
    })();
    if let Err(e) = stream_res {
        drop(dst);
        unsafe {
            libc::unlinkat(dest_fd, c.as_ptr(), 0);
        }
        return Err(e);
    }
    Ok(true)
}

fn cleanup_work_dir_at(parent_fd: RawFd, work_name: &str) {
    let Ok(work_c) = CString::new(work_name) else {
        return;
    };
    // SAFETY: `O_DIRECTORY | O_NOFOLLOW` never follows a symlink.
    let fd = unsafe {
        libc::openat(
            parent_fd,
            work_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd >= 0 {
        let dir_file = unsafe { File::from_raw_fd(fd) };
        if let Ok(entries) = fs::read_dir(format!("/proc/self/fd/{}", dir_file.as_raw_fd())) {
            for entry in entries.flatten() {
                if let Ok(ec) = CString::new(entry.file_name().as_bytes()) {
                    unsafe {
                        libc::unlinkat(dir_file.as_raw_fd(), ec.as_ptr(), 0);
                    }
                }
            }
        }
        drop(dir_file);
        unsafe {
            libc::unlinkat(parent_fd, work_c.as_ptr(), libc::AT_REMOVEDIR);
        }
    }
}

fn open_staging_parent(locked: bool) -> Result<(PathBuf, File), String> {
    if locked {
        let dir = open_state_dir()?;
        Ok((Path::new("/run").join(STATE_DIR_NAME), dir))
    } else {
        let root = open_dir_nofollow(Path::new("/"))?;
        verify_dir_uid(&root, "/", 0)?;
        let var = open_sub_dir_nofollow(root.as_raw_fd(), "var", 0)?;
        let cache = open_sub_dir_nofollow(var.as_raw_fd(), "cache", 0)?;
        let dir = open_or_create_dir_nofollow(cache.as_raw_fd(), STATE_DIR_NAME, 0o700, 0, 0)?;
        Ok((Path::new(PERSISTENT_CACHE_PARENT).join(STATE_DIR_NAME), dir))
    }
}

fn open_fresh_staging_dir(locked: bool, iface: &str) -> Result<(PathBuf, File), String> {
    let (parent_path, parent_fd) = open_staging_parent(locked)?;
    let work = format!("work-{iface}");
    cleanup_work_dir_at(parent_fd.as_raw_fd(), &work);
    let dir = open_or_create_dir_nofollow(parent_fd.as_raw_fd(), &work, 0o700, 0, 0)?;
    verify_dir_uid(&dir, &work, 0)?;
    Ok((parent_path.join(work), dir))
}

fn open_existing_staging_dir(locked: bool, iface: &str, recorded: &str) -> Result<File, String> {
    let expected = if locked {
        Path::new("/run")
            .join(STATE_DIR_NAME)
            .join(format!("work-{iface}"))
    } else {
        Path::new(PERSISTENT_CACHE_PARENT)
            .join(STATE_DIR_NAME)
            .join(format!("work-{iface}"))
    };
    if Path::new(recorded) != expected {
        return Err(format!("unexpected staging_dir '{recorded}'"));
    }
    let (_parent_path, parent_fd) = open_staging_parent(locked)?;
    open_sub_dir_nofollow(parent_fd.as_raw_fd(), &format!("work-{iface}"), 0)
}

fn cleanup_all_staging_for_iface(iface: &str) {
    let work = format!("work-{iface}");
    for locked in [true, false] {
        if let Ok((_path, parent_fd)) = open_staging_parent(locked) {
            cleanup_work_dir_at(parent_fd.as_raw_fd(), &work);
        }
    }
}

fn finalize_regular_file_at(dir_fd: RawFd, name: &str, uid: u32, gid: u32) -> Result<(), String> {
    let c = CString::new(name).map_err(|_| format!("invalid filename '{name}'"))?;
    // SAFETY: `O_NOFOLLOW` rejects symlinks; `fstat` below enforces single-link regular files.
    let fd = unsafe {
        libc::openat(
            dir_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(format!("openat {name}: {err}"));
    }
    // SAFETY: wrap immediately so fd closes on all paths.
    let file = unsafe { File::from_raw_fd(fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(file.as_raw_fd(), &mut st) } != 0 {
        return Err(format!("fstat {name}: {}", std::io::Error::last_os_error()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(format!("'{name}' is not a regular file"));
    }
    if st.st_nlink != 1 {
        return Err(format!(
            "refusing hardlinked file '{name}' (nlink={})",
            st.st_nlink
        ));
    }
    if st.st_uid != 0 && st.st_uid != uid {
        return Err(format!("unexpected owner uid {} on '{name}'", st.st_uid));
    }
    // SAFETY: descriptor verified as single-link regular file owned by root or target user.
    unsafe {
        let _ = libc::fchmod(file.as_raw_fd(), 0o600);
        if libc::geteuid() == 0 {
            let _ = libc::fchown(file.as_raw_fd(), uid, gid);
        }
    }
    Ok(())
}

fn active_session() -> Option<String> {
    let hub = format!("/run/user/{TARGET_UID}/cz-targets.json");
    cz_hub::session::active_session_in(Path::new(&hub))
}

fn open_captures_leaf(
    caps: File,
    session: Option<&str>,
    uid: u32,
    gid: u32,
) -> Result<File, String> {
    let mut dir = caps;
    if let Some(name) = session {
        for part in ["sessions", name, "artifacts"] {
            dir = open_or_create_dir_nofollow(dir.as_raw_fd(), part, 0o700, uid, gid)?;
        }
    }
    open_or_create_dir_nofollow(dir.as_raw_fd(), LEAF, 0o700, uid, gid)
}

fn open_loot_dir(locked: bool, session: Option<&str>) -> Result<(PathBuf, File), String> {
    let root = open_dir_nofollow(Path::new("/"))?;
    verify_dir_uid(&root, "/", 0)?;
    if locked {
        let run = open_sub_dir_nofollow(root.as_raw_fd(), "run", 0)?;
        let user = open_sub_dir_nofollow(run.as_raw_fd(), "user", 0)?;
        let uid_str = TARGET_UID.to_string();
        let rt = open_sub_dir_nofollow(user.as_raw_fd(), &uid_str, TARGET_UID)?;
        let base = open_or_create_dir_nofollow(
            rt.as_raw_fd(),
            "cz-loot",
            0o700,
            TARGET_UID,
            TARGET_GID,
        )?;
        verify_dir_uid(&base, "cz-loot", TARGET_UID)?;
        let leaf =
            open_or_create_dir_nofollow(base.as_raw_fd(), LEAF, 0o700, TARGET_UID, TARGET_GID)?;
        verify_dir_uid(&leaf, LEAF, TARGET_UID)?;
        Ok((
            PathBuf::from(format!("/run/user/{TARGET_UID}"))
                .join("cz-loot")
                .join(LEAF),
            leaf,
        ))
    } else {
        let home_parent = open_sub_dir_nofollow(root.as_raw_fd(), "home", 0)?;
        let home = open_sub_dir_nofollow(home_parent.as_raw_fd(), "kali", TARGET_UID)?;
        let caps = open_or_create_dir_nofollow(
            home.as_raw_fd(),
            "captures",
            0o755,
            TARGET_UID,
            TARGET_GID,
        )?;
        verify_dir_uid(&caps, "captures", TARGET_UID)?;
        let leaf = open_captures_leaf(caps, session, TARGET_UID, TARGET_GID)?;
        verify_dir_uid(&leaf, LEAF, TARGET_UID)?;
        Ok((captures_leaf(session), leaf))
    }
}

fn captures_leaf(session: Option<&str>) -> PathBuf {
    let captures = Path::new(TARGET_HOME).join("captures");
    cz_hub::session::captures_path(&captures, session, LEAF)
}

/// `Some(None)` is the folder outside of a session.
fn session_of(loot_dir: &str) -> Option<Option<String>> {
    if Path::new(loot_dir) == captures_leaf(None) {
        return Some(None);
    }
    let name = loot_dir
        .strip_prefix(&format!("{TARGET_HOME}/captures/sessions/"))?
        .strip_suffix(&format!("/artifacts/{LEAF}"))?;
    (cz_hub::session::sanitize_session_name(name) == Some(name)).then(|| Some(name.to_owned()))
}

fn open_existing_loot_dir(loot_dir: &str) -> Result<File, String> {
    if loot_dir == format!("/run/user/{TARGET_UID}/cz-loot/{LEAF}") {
        return Ok(open_loot_dir(true, None)?.1);
    }
    let session =
        session_of(loot_dir).ok_or_else(|| format!("unexpected loot_dir '{loot_dir}'"))?;
    Ok(open_loot_dir(false, session.as_deref())?.1)
}

fn open_state_dir() -> Result<File, String> {
    let run = open_dir_nofollow(Path::new("/run"))?;
    // czctl runs as the user, and looks here for a capture that still runs.
    open_or_create_dir_nofollow(run.as_raw_fd(), STATE_DIR_NAME, 0o750, 0, TARGET_GID)
}

fn nm_is_managed(iface: &str) -> bool {
    let Ok(out) = Command::new("/usr/bin/nmcli")
        .args(["-t", "-f", "DEVICE,STATE", "device"])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let prefix = format!("{iface}:");
    text.lines()
        .find(|l| l.starts_with(&prefix))
        .is_some_and(|l| !l.ends_with(":unmanaged"))
}

fn nm_set_managed(iface: &str, managed: bool) {
    let _ = Command::new("/usr/bin/nmcli")
        .args([
            "device",
            "set",
            iface,
            "managed",
            if managed { "yes" } else { "no" },
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn proc_matches(pid: u32, expected_prefix: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .is_some_and(|c| c.trim().starts_with(expected_prefix))
}

fn stop_daemon(pid: Option<u32>, comm_prefix: &str) {
    let Some(pid) = pid else { return };
    if pid == 0 || !proc_matches(pid, comm_prefix) {
        return;
    }
    // SAFETY: verified target PID matches expected daemon comm.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline && proc_matches(pid, comm_prefix) {
        thread::sleep(Duration::from_millis(25));
    }
    if proc_matches(pid, comm_prefix) {
        // SAFETY: escalate to SIGKILL after SIGTERM grace period.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn state_file_path(iface: &str) -> PathBuf {
    Path::new("/run")
        .join(STATE_DIR_NAME)
        .join(format!("{iface}.json"))
}

fn write_state_file(dir_fd: RawFd, iface: &str, json: &str) -> Result<(), String> {
    let dir = PathBuf::from(format!("/proc/self/fd/{dir_fd}"));
    let tmp = dir.join(format!(".{iface}.tmp"));
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let mut commit = || -> std::io::Result<()> {
        file.write_all(json.as_bytes())?;
        if unsafe { libc::geteuid() } == 0 {
            std::os::unix::fs::fchown(&file, Some(0), Some(TARGET_GID))?;
        }
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o640) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        file.sync_all()?;
        fs::rename(&tmp, dir.join(format!("{iface}.json")))
    };
    commit().map_err(|e| {
        let _ = fs::remove_file(tmp);
        e.to_string()
    })
}

struct Startup<F: FnOnce()> {
    children: Vec<Child>,
    rollback: Option<F>,
}

impl<F: FnOnce()> Drop for Startup<F> {
    fn drop(&mut self) {
        if let Some(restore) = self.rollback.take() {
            for child in &mut self.children {
                let _ = child.kill();
                let _ = child.wait();
            }
            restore();
        }
    }
}

fn serialized(action: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let dir = open_state_dir()?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(format!("/proc/self/fd/{}/.lock", dir.as_raw_fd()))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    action()
}

fn restore_iface(iface: &str, old_managed: bool) {
    if !is_wireless_iface(iface) {
        return;
    }
    let _ = Command::new("/usr/sbin/ip")
        .args(["link", "set", iface, "down"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("/usr/sbin/iw")
        .args(["dev", iface, "set", "type", "managed"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("/usr/sbin/ip")
        .args(["link", "set", iface, "up"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if old_managed {
        nm_set_managed(iface, true);
    }
}

struct StagingCleanup<'a> {
    iface: &'a str,
}

impl Drop for StagingCleanup<'_> {
    fn drop(&mut self) {
        cleanup_all_staging_for_iface(self.iface);
    }
}

fn apply_child_fsize_limit(cmd: &mut Command, max_bytes: Option<u64>) {
    if let Some(limit) = max_bytes {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setrlimit` is async-signal-safe between `fork` and `exec`.
        unsafe {
            cmd.pre_exec(move || {
                let rlim = libc::rlimit {
                    rlim_cur: limit as libc::rlim_t,
                    rlim_max: limit as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &rlim) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

fn cmd_stop(iface: &str) -> Result<(), String> {
    validate_iface(iface)?;
    let _cleanup = StagingCleanup { iface };
    let path = state_file_path(iface);
    let raw = match fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        other => other.map_err(|e| e.to_string())?,
    };
    let st: MonState =
        serde_json::from_slice(&raw).map_err(|e| format!("Invalid state for {iface}: {e}"))?;
    if st.iface != iface || validate_stamp(&st.stamp).is_err() {
        return Err("Refusing mismatched monitor state".into());
    }
    stop_daemon(st.hcx_pid, "hcxdumptool");
    stop_daemon(st.nmea_pid, "hcxnmealog");
    restore_iface(iface, st.old_managed);

    let mut publish_err: Option<String> = None;
    let names = [
        format!("hs_{}.pcapng", st.stamp),
        format!("ext_{}.tsv", st.stamp),
        format!("ext_{}.nmea", st.stamp),
    ];
    if !st.staging_dir.is_empty() {
        let max_bytes = if st.locked {
            TMPFS_CAPTURE_MAX_BYTES
        } else {
            DISK_CAPTURE_MAX_BYTES
        };
        let res = open_existing_staging_dir(st.locked, iface, &st.staging_dir).and_then(|sdir| {
            let ddir = open_existing_loot_dir(&st.loot_dir)?;
            for name in &names {
                publish_staged_file_at(
                    sdir.as_raw_fd(),
                    ddir.as_raw_fd(),
                    name,
                    0,
                    TARGET_UID,
                    TARGET_GID,
                    max_bytes,
                )?;
            }
            Ok(())
        });
        if let Err(e) = res {
            publish_err = Some(e);
        }
    } else if let Ok(dir) = open_existing_loot_dir(&st.loot_dir) {
        for name in &names {
            let _ = finalize_regular_file_at(dir.as_raw_fd(), name, TARGET_UID, TARGET_GID);
        }
    }
    fs::remove_file(&path).map_err(|e| e.to_string())?;
    if let Some(e) = publish_err {
        return Err(e);
    }
    Ok(())
}

/// `--rcascan` is a scan of its own: hcxdumptool 7.1.2 does not write a capture with it.
fn hcxdumptool_args(iface: &str, pcapng: &Path) -> Vec<String> {
    let pcapng = pcapng.display().to_string();
    ["-i", iface, "-w", &pcapng, "-F", "--rds=0"]
        .map(String::from)
        .to_vec()
}

/// An unnamed file for what the tool says. A pipe would end the capture with SIGPIPE once
/// this helper has exited.
fn message_file() -> Option<File> {
    // SAFETY: the name is a NUL-terminated literal, and the new descriptor is owned here.
    let fd = unsafe { libc::memfd_create(c"cz-wardrive-mon".as_ptr(), libc::MFD_CLOEXEC) };
    (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
}

/// Wait `settle` for a start that fails, and return why it did.
fn check_started(child: &mut Child, said: Option<File>, settle: Duration) -> Result<(), String> {
    let until = Instant::now() + settle;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(25)),
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("hcxdumptool: {e}")),
        }
    };
    let mut text = String::new();
    if let Some(mut file) = said {
        let _ = file.seek(SeekFrom::Start(0));
        let mut raw = Vec::new();
        let _ = file.take(4096).read_to_end(&mut raw);
        text = String::from_utf8_lossy(&raw).into_owned();
    }
    let why = text.lines().map(str::trim).rfind(|l| !l.is_empty());
    let why = why.unwrap_or("it gave no reason. Does the adapter support monitor mode?");
    Err(format!("hcxdumptool stopped ({status}): {why}"))
}

fn cmd_start(iface: &str, stamp: &str) -> Result<(), String> {
    validate_iface(iface)?;
    validate_stamp(stamp)?;
    if cz_cap::passive_enabled() {
        return Err("Passive is on: handshake capture is locked".into());
    }
    if !is_wireless_iface(iface) {
        return Err(format!(
            "interface '{iface}' is not a present wireless device"
        ));
    }
    cmd_stop(iface)?;

    let state_dir = open_state_dir()?;
    let locked = vault_locked();
    let (loot_dir_path, _loot_dir_fd) = open_loot_dir(locked, active_session().as_deref())?;
    let (staging_path, staging_fd) = open_fresh_staging_dir(locked, iface)?;
    let pcapng_name = format!("hs_{stamp}.pcapng");
    let tsv_name = format!("ext_{stamp}.tsv");
    let nmea_name = format!("ext_{stamp}.nmea");
    let staged_pcapng = staging_path.join(&pcapng_name);
    let staged_tsv = staging_path.join(&tsv_name);
    let staged_nmea = staging_path.join(&nmea_name);
    let dest_pcapng = loot_dir_path.join(&pcapng_name);
    let dest_tsv = loot_dir_path.join(&tsv_name);
    let dest_nmea = loot_dir_path.join(&nmea_name);

    let old_managed = nm_is_managed(iface);
    let mut guard = Startup {
        children: Vec::new(),
        rollback: Some(|| {
            restore_iface(iface, old_managed);
            cleanup_all_staging_for_iface(iface);
        }),
    };
    create_private_file_at(staging_fd.as_raw_fd(), &tsv_name, 0, 0)?;
    create_private_file_at(staging_fd.as_raw_fd(), &nmea_name, 0, 0)?;
    if old_managed {
        nm_set_managed(iface, false);
        thread::sleep(Duration::from_millis(150));
    }

    // SAFETY: set restrictive umask so newly created pcapng inherits 0600.
    unsafe {
        libc::umask(0o077);
    }

    let fsize_cap = locked.then_some(TMPFS_CAPTURE_MAX_BYTES);
    let said = message_file();
    let mut hcx_cmd = Command::new("/usr/bin/hcxdumptool");
    hcx_cmd
        .args(hcxdumptool_args(iface, &staged_pcapng))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            said.as_ref()
                .and_then(|f| f.try_clone().ok())
                .map_or_else(Stdio::null, Stdio::from),
        );
    apply_child_fsize_limit(&mut hcx_cmd, fsize_cap);
    let hcx_pid = hcx_cmd
        .spawn()
        .map_err(|e| format!("cannot start hcxdumptool: {e}"))
        .and_then(|child| {
            guard.children.push(child);
            let child = &mut guard.children[0];
            check_started(child, said, HCX_SETTLE).map(|()| child.id())
        })?;

    let mut nmea_cmd = Command::new("/usr/bin/hcxnmealog");
    nmea_cmd
        .args([
            "-i",
            iface,
            "-d",
            "gpsd",
            "-t",
            &staged_tsv.display().to_string(),
            "-n",
            &staged_nmea.display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_child_fsize_limit(&mut nmea_cmd, fsize_cap);
    let child = nmea_cmd.spawn().map_err(|e| e.to_string())?;
    let nmea_pid = Some(child.id());
    guard.children.push(child);

    let st = MonState {
        iface: iface.into(),
        stamp: stamp.into(),
        loot_dir: loot_dir_path.display().to_string(),
        staging_dir: staging_path.display().to_string(),
        locked,
        pcapng: dest_pcapng.display().to_string(),
        tsv: dest_tsv.display().to_string(),
        nmea: dest_nmea.display().to_string(),
        old_managed,
        hcx_pid: Some(hcx_pid),
        nmea_pid,
    };
    let json = serde_json::to_string(&st).map_err(|e| e.to_string())?;
    write_state_file(state_dir.as_raw_fd(), iface, &json)?;
    guard.rollback = None;

    println!("{}", json);
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = match args.as_slice() {
        [cmd, iface, stamp] if cmd == "start" => serialized(|| cmd_start(iface, stamp)),
        [cmd, iface] if cmd == "stop" => serialized(|| cmd_stop(iface)),
        _ => {
            eprintln!(
                "Usage:\n  cz-wardrive-mon start <iface> <stamp>\n  cz-wardrive-mon stop <iface>"
            );
            process::exit(2);
        }
    };
    if let Err(e) = res {
        eprintln!("cz-wardrive-mon: {e}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn failed_commit_reaps_and_restores() {
        let mut restored = false;
        let child = Command::new("sleep").arg("20").spawn().unwrap();
        let pid = child.id();
        {
            let _guard = Startup {
                children: vec![child],
                rollback: Some(|| restored = true),
            };
            assert!(write_state_file(-1, "test", "{}").is_err());
        }
        assert!(restored);
        assert_eq!(
            unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn rejects_reserved_and_malformed_ifaces() {
        assert!(validate_iface("wlan1").is_ok());
        assert!(validate_iface("wlx00c0ca12345").is_ok());
        for bad in [
            "",
            "wlan0",
            "lo",
            "usb0",
            "eth0",
            "lan0",
            "wg0",
            "tun0",
            "../wlan1",
            "wlan1;id",
            "wlan1234567890123",
        ] {
            assert!(validate_iface(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn a_capture_never_asks_for_a_scan_only_run() {
        let args = hcxdumptool_args("wlan1", Path::new("/x/hs_1.pcapng"));
        assert_eq!(args[..4], ["-i", "wlan1", "-w", "/x/hs_1.pcapng"]);
        assert!(!args.iter().any(|a| a.contains("rcascan")), "{args:?}");
    }

    #[test]
    fn a_tool_that_stops_at_once_says_why() {
        let start = |script: &str, settle: u64| {
            let said = message_file().unwrap();
            let mut child = Command::new("/bin/sh")
                .args(["-c", script])
                .stderr(said.try_clone().unwrap())
                .spawn()
                .unwrap();
            let res = check_started(&mut child, Some(said), Duration::from_millis(settle));
            let _ = child.kill();
            let _ = child.wait();
            res
        };
        let err = start("echo start >&2; echo no monitor mode >&2; exit 1", 5000).unwrap_err();
        assert!(
            err.contains("exit status: 1") && err.ends_with("no monitor mode"),
            "{err}"
        );
        assert!(start("exit 0", 5000)
            .unwrap_err()
            .contains("gave no reason"));
        assert_eq!(start("exec sleep 5", 80), Ok(()));
    }

    #[test]
    fn staged_publication_streams_verified_0600_files_rejects_swaps_and_cleans_staging() {
        use std::os::unix::fs::MetadataExt;

        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        let base = env::temp_dir().join(format!("cz-mon-stage-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let base_fd = open_dir_nofollow(&base).unwrap();

        let staging =
            open_or_create_dir_nofollow(base_fd.as_raw_fd(), "work-wlan1", 0o700, uid, gid)
                .unwrap();
        let dest =
            open_or_create_dir_nofollow(base_fd.as_raw_fd(), "dest", 0o700, uid, gid).unwrap();

        fs::write(base.join("work-wlan1/hs_1.pcapng"), b"pcapng-bytes").unwrap();
        fs::write(base.join("work-wlan1/ext_1.tsv"), b"1\t2\n").unwrap();

        assert_eq!(
            publish_staged_file_at(
                staging.as_raw_fd(),
                dest.as_raw_fd(),
                "hs_1.pcapng",
                uid,
                uid,
                gid,
                1024,
            ),
            Ok(true)
        );
        assert_eq!(
            publish_staged_file_at(
                staging.as_raw_fd(),
                dest.as_raw_fd(),
                "absent.nmea",
                uid,
                uid,
                gid,
                1024,
            ),
            Ok(false)
        );
        let meta = fs::symlink_metadata(base.join("dest/hs_1.pcapng")).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(
            fs::read(base.join("dest/hs_1.pcapng")).unwrap(),
            b"pcapng-bytes"
        );

        let victim = base.join("victim");
        fs::write(&victim, b"keep").unwrap();
        symlink(&victim, base.join("dest/ext_1.tsv")).unwrap();
        assert!(publish_staged_file_at(
            staging.as_raw_fd(),
            dest.as_raw_fd(),
            "ext_1.tsv",
            uid,
            uid,
            gid,
            1024,
        )
        .is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep");

        fs::write(base.join("work-wlan1/big.pcapng"), [7u8; 64]).unwrap();
        assert!(publish_staged_file_at(
            staging.as_raw_fd(),
            dest.as_raw_fd(),
            "big.pcapng",
            uid,
            uid,
            gid,
            16,
        )
        .is_err());
        assert!(!base.join("dest/big.pcapng").exists());

        symlink(&base, base.join("swapped_dest")).unwrap();
        assert!(open_sub_dir_nofollow(base_fd.as_raw_fd(), "swapped_dest", uid).is_err());

        drop(staging);
        cleanup_work_dir_at(base_fd.as_raw_fd(), "work-wlan1");
        assert!(!base.join("work-wlan1").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn rejects_malformed_stamps() {
        assert!(validate_stamp("20261222-010203").is_ok());
        assert!(validate_stamp("20261222T010203Z").is_ok());
        for bad in [
            "",
            "../evil",
            "2026/01/02",
            "2026..01",
            "a b",
            "1234567890123456789012345",
        ] {
            assert!(validate_stamp(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn vault_status_text_distinguishes_locked_from_unlocked() {
        assert_eq!(parse_vault_status_text("Vault: locked\n"), Some(true));
        assert_eq!(parse_vault_status_text("Vault: unlocked\n"), Some(false));
        assert_eq!(parse_vault_status_text("Vault: open\n"), Some(false));
        assert_eq!(parse_vault_status_text("Vault: off\n"), Some(false));
        assert_eq!(
            parse_vault_status_text("Vault: unconfigured\n"),
            Some(false)
        );
        assert_eq!(parse_vault_status_text("unknown\n"), None);
    }

    #[test]
    fn a_capture_goes_to_the_session_and_is_found_again() {
        for session in [None, Some("ops-1")] {
            let dir = captures_leaf(session).display().to_string();
            assert_eq!(session_of(&dir), Some(session.map(str::to_owned)), "{dir}");
        }
        for bad in [
            "/etc",
            "/home/kali/captures/sessions/../artifacts/cz-wardrive",
            "/home/kali/captures/sessions/a/b/artifacts/cz-wardrive",
            "/home/kali/captures/sessions//artifacts/cz-wardrive",
        ] {
            assert_eq!(session_of(bad), None, "{bad}");
        }

        // SAFETY: neither has preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let base = std::env::temp_dir().join(format!("cz-wmon-session-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let open = || open_dir_nofollow(&base).unwrap();
        open_captures_leaf(open(), Some("ops-1"), uid, gid).unwrap();
        assert!(base.join("sessions/ops-1/artifacts/cz-wardrive").is_dir());
        symlink("/tmp", base.join("sessions/ops-2")).unwrap();
        assert!(open_captures_leaf(open(), Some("ops-2"), uid, gid).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn nofollow_helpers_reject_symlinks_and_hardlinks() {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        let base = std::env::temp_dir().join(format!("cz-wmon-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let victim = base.join("victim.txt");
        fs::write(&victim, "untouched").unwrap();
        let victim_dir = base.join("victim_dir");
        fs::create_dir_all(&victim_dir).unwrap();

        let dir = open_dir_nofollow(&base).unwrap();
        symlink(&victim_dir, base.join("link_dir")).unwrap();
        assert!(open_or_create_dir_nofollow(dir.as_raw_fd(), "link_dir", 0o700, uid, gid).is_err());

        let fifo = CString::new(base.join("fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(finalize_regular_file_at(dir.as_raw_fd(), "fifo", uid, gid).is_err());
        symlink(&victim, base.join("link_file")).unwrap();
        assert!(create_private_file_at(dir.as_raw_fd(), "link_file", uid, gid).is_err());
        assert!(finalize_regular_file_at(dir.as_raw_fd(), "link_file", uid, gid).is_err());

        fs::hard_link(&victim, base.join("hard_file")).unwrap();
        assert!(finalize_regular_file_at(dir.as_raw_fd(), "hard_file", uid, gid).is_err());

        create_private_file_at(dir.as_raw_fd(), "good.tsv", uid, gid).unwrap();
        finalize_regular_file_at(dir.as_raw_fd(), "good.tsv", uid, gid).unwrap();

        let _ = fs::remove_dir_all(&base);
    }
}
