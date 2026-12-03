//! XDG Base Directory, runtime directory (`0700`), and FHS binary resolution helpers.
//!
//! Resolves home, configuration, state, and runtime paths dynamically via POSIX
//! environment variables and `getpwuid_r(geteuid())` without hardcoded usernames
//! or world-writable `/tmp` files.

use std::ffi::CStr;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

fn passwd_home(uid: libc::uid_t) -> Option<PathBuf> {
    let mut pwd = unsafe { std::mem::zeroed::<libc::passwd>() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 4096];
    let rc = unsafe {
        libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result)
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_string_lossy();
    if dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(dir.into_owned()))
    }
}

/// Active user home directory (`$HOME`, else `/etc/passwd` entry for `geteuid()`).
pub fn user_home() -> PathBuf {
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    let uid = unsafe { libc::geteuid() };
    passwd_home(uid).unwrap_or_else(|| PathBuf::from("/var/empty"))
}

/// XDG configuration base directory (`$XDG_CONFIG_HOME` or `$HOME/.config`).
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".config"))
}

/// XDG state base directory (`$XDG_STATE_HOME` or `$HOME/.local/state`).
pub fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".local/state"))
}

fn ensure_private_dir(path: &Path) -> bool {
    if path.is_dir() {
        return true;
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .is_ok()
}

/// Per-user runtime directory (`$XDG_RUNTIME_DIR` or `/run/user/$UID`, mode `0700`).
pub fn runtime_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(dir);
        if p.is_dir() || ensure_private_dir(&p) {
            return p;
        }
    }
    let uid = unsafe { libc::geteuid() };
    let run_uid = PathBuf::from(format!("/run/user/{uid}"));
    if run_uid.is_dir() {
        return run_uid;
    }
    if uid == 0 {
        let root_run = PathBuf::from("/run/czctl-0");
        if ensure_private_dir(&root_run) {
            return root_run;
        }
    }
    let fallback = state_dir().join("run");
    let _ = ensure_private_dir(&fallback);
    fallback
}

/// Private `0700` runtime subdirectory (`$XDG_RUNTIME_DIR/czctl`) for session state.
pub fn czctl_runtime_dir() -> PathBuf {
    let dir = runtime_dir().join("czctl");
    let _ = ensure_private_dir(&dir);
    dir
}

/// Read a user preference from `$XDG_CONFIG_HOME/{czctl,flipctl}/<name>`, preferring the newest edit.
pub fn read_pref(name: &str) -> Option<String> {
    let base = config_dir();
    let cz_path = base.join("czctl").join(name);
    let fl_path = base.join("flipctl").join(name);
    let cz_mtime = std::fs::metadata(&cz_path).and_then(|m| m.modified()).ok();
    let fl_mtime = std::fs::metadata(&fl_path).and_then(|m| m.modified()).ok();
    let order = match (cz_mtime, fl_mtime) {
        (Some(c), Some(f)) if f > c => [fl_path, cz_path],
        _ => [cz_path, fl_path],
    };
    for p in order {
        if let Ok(text) = std::fs::read_to_string(p) {
            return Some(text);
        }
    }
    None
}

fn atomic_write_file(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)?;
    if let Err(e) = file.write_all(content).and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Save a user preference atomically (`rename(2)`) to `$XDG_CONFIG_HOME/czctl/<name>` and `flipctl/<name>`.
pub fn write_pref(name: &str, content: &str) -> std::io::Result<()> {
    let base = config_dir();
    let mode = if name == "remote_pin" { 0o600 } else { 0o644 };
    let res = atomic_write_file(&base.join("czctl").join(name), content.as_bytes(), mode);
    let _ = atomic_write_file(&base.join("flipctl").join(name), content.as_bytes(), mode);
    res
}

/// Resolve an OS helper binary in `/usr/bin` first, falling back to `/usr/local/bin`.
pub fn cz_bin(name: &str) -> Option<PathBuf> {
    for prefix in ["/usr/bin", "/usr/local/bin"] {
        let p = Path::new(prefix).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Resolve an OS helper binary path as a `String`, defaulting to `/usr/bin/<name>`.
pub fn cz_bin_str(name: &str) -> String {
    cz_bin(name)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("/usr/bin/{name}"))
}

/// Non-blocking Linux `inotify` watcher for XDG config, runtime socket, and `/etc/default` updates.
pub struct ConfigWatch {
    fd: i32,
}

impl ConfigWatch {
    pub fn new() -> Self {
        let base = config_dir();
        let _ = std::fs::create_dir_all(base.join("czctl"));
        let _ = std::fs::create_dir_all(base.join("flipctl"));
        let _ = std::fs::create_dir_all(base.join("cardputerzero"));
        let rt = runtime_dir();
        Self::watch_dirs(&[
            base.join("czctl"),
            base.join("flipctl"),
            base.join("cardputerzero"),
            rt,
            PathBuf::from("/etc/default"),
        ])
    }

    pub fn watch_dirs(dirs: &[PathBuf]) -> Self {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd >= 0 {
            let mask = libc::IN_CLOSE_WRITE
                | libc::IN_MOVED_TO
                | libc::IN_CREATE
                | libc::IN_DELETE
                | libc::IN_ATTRIB;
            for dir in dirs {
                if let Ok(cstr) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) {
                    unsafe {
                        libc::inotify_add_watch(fd, cstr.as_ptr(), mask);
                    }
                }
            }
        }
        Self { fd }
    }

    /// Drain all queued `inotify` events; returns `true` if any watched file changed.
    pub fn poll_changed(&mut self) -> bool {
        if self.fd < 0 {
            return false;
        }
        let mut changed = false;
        let mut buf = [0u8; 1024];
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                changed = true;
            } else {
                break;
            }
        }
        changed
    }
}

impl Default for ConfigWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ConfigWatch {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_passwd_home_and_private_runtime_dir() {
        let h = user_home();
        assert!(!h.as_os_str().is_empty());
        let rt = czctl_runtime_dir();
        assert!(rt.ends_with("czctl"));
        assert!(rt.is_dir());
    }

    #[test]
    fn inotify_config_watch_reports_writes_without_polling() {
        let td = std::env::temp_dir().join(format!("cz-inotify-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let mut watch = ConfigWatch::watch_dirs(std::slice::from_ref(&td));
        assert!(!watch.poll_changed());
        std::fs::write(td.join("web_kvm_mode"), "usb\n").unwrap();
        assert!(watch.poll_changed());
        assert!(!watch.poll_changed());
        let _ = std::fs::remove_dir_all(&td);
    }
}
