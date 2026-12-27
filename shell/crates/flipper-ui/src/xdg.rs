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
    let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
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
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path).is_ok()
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

/// Read a user preference from `<base>/czctl/<name>`. Releases up to v0.14.0 also saved in
/// `flipctl`, which is only read, for a setting that has not been saved since.
pub fn read_pref_in(base: &Path, name: &str) -> Option<String> {
    ["czctl", "flipctl"]
        .iter()
        .find_map(|dir| std::fs::read_to_string(base.join(dir).join(name)).ok())
}

/// Read a user preference as [`read_pref_in`] does, from `$XDG_CONFIG_HOME`.
pub fn read_pref(name: &str) -> Option<String> {
    read_pref_in(&config_dir(), name)
}

pub(crate) fn atomic_write_file(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("pref");
    let tmp = path.with_file_name(format!(".{base_name}.tmp.{}.{seq}", std::process::id()));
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

/// Save a user preference atomically (`rename(2)`) as `<base>/czctl/<name>`.
pub fn write_pref_in(base: &Path, name: &str, content: &str) -> std::io::Result<()> {
    let mode = if name == "remote_pin" { 0o600 } else { 0o644 };
    atomic_write_file(&base.join("czctl").join(name), content.as_bytes(), mode)
}

/// Save a user preference atomically (`rename(2)`) as `$XDG_CONFIG_HOME/czctl/<name>`.
pub fn write_pref(name: &str, content: &str) -> std::io::Result<()> {
    write_pref_in(&config_dir(), name, content)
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

/// Non-blocking Linux `inotify` watcher for XDG config, runtime socket, `/run/cz-tunnel`, `/etc/default`, and `/dev/input` updates.
pub struct ConfigWatch {
    fd: i32,
    tunnel_dir: Option<PathBuf>,
    tunnel_watched: bool,
}

impl ConfigWatch {
    pub fn new() -> Self {
        Self::in_base(&config_dir())
    }

    fn in_base(base: &Path) -> Self {
        let _ = std::fs::create_dir_all(base.join("czctl"));
        let _ = std::fs::create_dir_all(base.join("cardputerzero"));
        let rt = runtime_dir();
        let tun_dir = std::env::var_os("CZ_TUNNEL_RUN_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/run/cz-tunnel"));
        let mut dirs = vec![
            base.join("czctl"),
            base.join("cardputerzero"),
            rt,
            PathBuf::from("/etc/default"),
            PathBuf::from("/dev/mapper"),
            tun_dir.clone(),
        ];
        if !tun_dir.is_dir() {
            if let Some(parent) = tun_dir.parent() {
                dirs.push(parent.to_path_buf());
            }
        }
        let mut w = Self::watch_dirs(&dirs);
        w.tunnel_watched = tun_dir.is_dir();
        w.tunnel_dir = Some(tun_dir);
        w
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
        Self { fd, tunnel_dir: None, tunnel_watched: false }
    }

    /// To poll for the next change, or `None` without `inotify`.
    pub fn fd(&self) -> Option<i32> {
        (self.fd >= 0).then_some(self.fd)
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
        if changed && !self.tunnel_watched {
            if let Some(tun_dir) = &self.tunnel_dir {
                if tun_dir.is_dir() {
                    let mask = libc::IN_CLOSE_WRITE
                        | libc::IN_MOVED_TO
                        | libc::IN_CREATE
                        | libc::IN_DELETE
                        | libc::IN_ATTRIB;
                    if let Ok(cstr) = std::ffi::CString::new(tun_dir.as_os_str().as_encoded_bytes())
                    {
                        let wd = unsafe { libc::inotify_add_watch(self.fd, cstr.as_ptr(), mask) };
                        if wd >= 0 {
                            self.tunnel_watched = true;
                        }
                    }
                }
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

    fn empty_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cz-pref-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_clean_home_gets_only_the_czctl_folder() {
        let td = empty_dir("clean");
        let mut watch = ConfigWatch::in_base(&td);
        watch.poll_changed();
        write_pref_in(&td, "theme", "og-flipper\n").unwrap();
        assert!(watch.poll_changed());
        assert_eq!(std::fs::read_to_string(td.join("czctl/theme")).unwrap(), "og-flipper\n");
        assert!(!td.join("flipctl").exists());
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn an_old_setting_is_read_and_never_changed() {
        let td = empty_dir("old");
        let old = td.join("flipctl/theme");
        std::fs::create_dir(td.join("flipctl")).unwrap();
        std::fs::write(&old, "og-flipper\n").unwrap();
        let before = std::fs::metadata(&old).unwrap().modified().unwrap();
        assert_eq!(read_pref_in(&td, "theme").as_deref(), Some("og-flipper\n"));
        assert!(!td.join("czctl").exists(), "reading saves nothing");

        write_pref_in(&td, "theme", "kali-dark\n").unwrap();
        assert_eq!(read_pref_in(&td, "theme").as_deref(), Some("kali-dark\n"));
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "og-flipper\n");
        assert_eq!(std::fs::metadata(&old).unwrap().modified().unwrap(), before);
        assert_eq!(std::fs::read_dir(td.join("flipctl")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn the_czctl_setting_wins_over_a_newer_old_one() {
        let td = empty_dir("both");
        write_pref_in(&td, "theme", "kali-dark\n").unwrap();
        std::fs::create_dir(td.join("flipctl")).unwrap();
        let old = std::fs::File::create(td.join("flipctl/theme")).unwrap();
        std::fs::write(td.join("flipctl/theme"), "og-flipper\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        old.set_modified(later).unwrap();
        assert_eq!(read_pref_in(&td, "theme").as_deref(), Some("kali-dark\n"));
        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn concurrent_write_pref_never_exposes_empty_or_partial_reads() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let td = std::env::temp_dir().join(format!("cz-atomic-pref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        write_pref_in(&td, "web_kvm_mode", "usb\n").unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for val in ["usb\n", "lan\n"] {
            let dir = td.clone();
            writers.push(std::thread::spawn(move || {
                for _ in 0..250 {
                    write_pref_in(&dir, "web_kvm_mode", val).unwrap();
                }
            }));
        }

        let mut readers = Vec::new();
        for _ in 0..2 {
            let dir = td.clone();
            let flag = Arc::clone(&done);
            readers.push(std::thread::spawn(move || {
                let mut reads = 0usize;
                while !flag.load(Ordering::Relaxed) || reads < 50 {
                    let got = read_pref_in(&dir, "web_kvm_mode");
                    assert!(
                        matches!(got.as_deref(), Some("usb\n") | Some("lan\n")),
                        "observed torn or empty preference read: {got:?}"
                    );
                    reads += 1;
                }
            }));
        }

        for w in writers {
            w.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        let leftover_tmp: Vec<_> = std::fs::read_dir(td.join("czctl"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover_tmp.is_empty(), "leftover temp files: {leftover_tmp:?}");
        let _ = std::fs::remove_dir_all(&td);
    }
}
