//! Where the vault is, and the variables that move it into a test folder.

use std::ffi::{OsStr, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use cz_os::strerror;

use super::error::{on, refused, Error, Result};
use super::kdf;
use super::sys;

pub const HOME: &str = "/home/kali";
const CAPTURES: &str = "captures";
pub const VAULT_DIR: &str = "/var/lib/cz-vault";
pub const IMAGE: &str = "/var/lib/cz-vault/vault.img";
pub const NEW_IMAGE: &str = "/var/lib/cz-vault/new.img";
const LOCK: &str = "/run/cz-vault.lock";
const ADOPTED: &str = "/run/cz-vault-adopted";
pub const RAM_CAPTURES: &std::ffi::CStr = c"cz-loot";

const FORBIDDEN: [&str; 4] = ["/var/tmp", "/proc", "/sys", "/dev"];
const DIRECT_TMP: [&str; 2] = ["/tmp", "/dev/shm"];

pub const STEALTH_CMD: &str = "CZ_VAULT_STEALTH_CMD";
pub const REBOOT_CMD: &str = "CZ_VAULT_REBOOT_STOCK_CMD";
const HOME_DIR: &str = "CZ_VAULT_HOME";
const TMP_DIR: &str = "CZ_VAULT_TMP";
const STATE_DIR: &str = "CZ_VAULT_STATE_DIR";
const RUNTIME_DIR: &str = "CZ_VAULT_RUNTIME_DIR";
pub const HUB_PATH: &str = "CZ_HUB_PATH";
pub const XDG_RUNTIME: &str = "XDG_RUNTIME_DIR";
const KEPT: [&str; 8] = [
    STEALTH_CMD,
    REBOOT_CMD,
    HOME_DIR,
    TMP_DIR,
    STATE_DIR,
    RUNTIME_DIR,
    HUB_PATH,
    XDG_RUNTIME,
];

/// The variables of the caller that count. No other one reaches a child.
#[derive(Clone, Debug, Default)]
pub struct Env(Vec<(&'static str, OsString)>);

impl Env {
    pub fn from_process() -> Self {
        Self(
            KEPT.iter()
                .filter_map(|k| Some((*k, std::env::var_os(k)?)))
                .collect(),
        )
    }

    #[cfg(test)]
    pub fn with(vars: &[(&'static str, &Path)]) -> Self {
        Self(
            vars.iter()
                .map(|(k, v)| (*k, v.as_os_str().to_owned()))
                .collect(),
        )
    }

    #[cfg(test)]
    pub fn and(mut self, key: &'static str, value: &str) -> Self {
        self.0.push((key, value.into()));
        self
    }

    pub fn all(&self) -> &[(&'static str, OsString)] {
        &self.0
    }

    /// As given, so also when it is empty.
    pub fn raw(&self, key: &str) -> Option<&OsStr> {
        self.0
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_os_str())
    }

    pub fn get(&self, key: &str) -> Option<&OsStr> {
        self.raw(key).filter(|v| !v.is_empty())
    }

    /// Whether a test moved anything. The device itself stays untouched then.
    pub fn harness(&self) -> bool {
        [
            HOME_DIR,
            TMP_DIR,
            STATE_DIR,
            RUNTIME_DIR,
            STEALTH_CMD,
            REBOOT_CMD,
        ]
        .iter()
        .any(|k| self.get(k).is_some())
    }

    /// Whether everything is in a test folder, so that no root is needed.
    pub fn userland(&self) -> bool {
        (self.get(HOME_DIR).is_some() && self.get(TMP_DIR).is_some())
            || self.get(STATE_DIR).is_some()
    }

    pub fn home(&self) -> PathBuf {
        self.get(HOME_DIR).unwrap_or(OsStr::new(HOME)).into()
    }

    pub fn target(&self) -> PathBuf {
        self.get(HOME_DIR).map_or_else(
            || Path::new(HOME).join(CAPTURES),
            |home| inside(home, CAPTURES),
        )
    }

    pub fn tmp(&self) -> PathBuf {
        self.get(TMP_DIR).unwrap_or(OsStr::new("/tmp")).into()
    }

    pub fn own_tmp(&self) -> Option<&OsStr> {
        self.get(TMP_DIR)
    }

    pub fn own_home(&self) -> Option<&OsStr> {
        self.get(HOME_DIR)
    }

    pub fn own_runtime(&self) -> Option<&OsStr> {
        self.get(RUNTIME_DIR)
    }

    pub fn state_dir(&self) -> PathBuf {
        match (self.get(STATE_DIR), self.get(HOME_DIR)) {
            (Some(dir), _) => dir.into(),
            (None, Some(home)) => inside(home, ".cz-vault"),
            (None, None) => VAULT_DIR.into(),
        }
    }

    /// Where `cz-boot-status` has its folder.
    pub fn var_lib(&self) -> PathBuf {
        if self.harness() {
            self.state_dir()
        } else {
            "/var/lib".into()
        }
    }

    pub fn lock_file(&self) -> Result<PathBuf> {
        if !self.userland() {
            return Ok(LOCK.into());
        }
        let base = self.state_dir();
        make_dirs(&base, 0o700)?;
        Ok(base.join("cz-vault.lock"))
    }

    pub fn adopted(&self) -> PathBuf {
        if self.harness() {
            self.state_dir().join("adopted")
        } else {
            ADOPTED.into()
        }
    }

    fn container_conf(&self) -> PathBuf {
        self.state_dir().join("container.conf")
    }

    /// The panel makes the same names.
    pub fn wipe_pin(&self, container: &str) -> PathBuf {
        let name = if container == IMAGE {
            "wipe-pin.json".to_string()
        } else {
            let id = kdf::hex(&kdf::sha256(container.as_bytes())[..8]);
            format!("wipe-pin-{id}.json")
        };
        self.state_dir().join(name)
    }

    pub fn runtime_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = self.own_runtime() {
            return Some(dir.into());
        }
        if self.harness() {
            return self.own_xdg_runtime().map(PathBuf::from);
        }
        Some(format!("/run/user/{}", owner().0).into())
    }

    /// `XDG_RUNTIME_DIR` of a test, never the one of a real login.
    pub fn own_xdg_runtime(&self) -> Option<&OsStr> {
        self.get(XDG_RUNTIME)
            .filter(|dir| !dir.as_bytes().starts_with(b"/run/"))
    }
}

fn inside(base: &OsStr, name: &str) -> PathBuf {
    let base = base.as_bytes();
    let end = base.iter().rposition(|b| *b != b'/').map_or(0, |at| at + 1);
    let mut path = base[..end].to_vec();
    path.push(b'/');
    path.extend_from_slice(name.as_bytes());
    OsString::from_vec(path).into()
}

pub fn owner() -> (u32, u32) {
    sys::user_ids(c"kali").unwrap_or_else(sys::effective_ids)
}

pub fn make_dirs(path: &Path, mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(on(parent))?;
    }
    match std::fs::DirBuilder::new().mode(mode).create(path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        done => done.map_err(on(path)),
    }
}

fn is_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn allowed(path: &str, target: &str) -> Result<()> {
    for folder in FORBIDDEN.into_iter().chain([target]) {
        if !folder.is_empty() && is_under(path, folder) {
            return refused(format!("container path not allowed under {folder}"));
        }
    }
    Ok(())
}

fn not_loose_in_tmp(path: &str) -> Result<()> {
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    if DIRECT_TMP.contains(&parent) {
        return refused(format!("container path cannot reside directly in {parent}"));
    }
    Ok(())
}

/// The path with the links in it resolved, as far as it exists.
fn real_path(path: &str) -> PathBuf {
    let path = Path::new(path);
    for base in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (base.canonicalize(), path.strip_prefix(base)) {
            return real.join(rest);
        }
    }
    path.into()
}

pub fn check_container(env: &Env, raw: &OsStr) -> Result<String> {
    let Some(path) = raw.to_str() else {
        return refused("invalid container path");
    };
    if path.is_empty() || path.chars().count() > 4096 || path.chars().any(|c| c < ' ') {
        return refused("invalid container path");
    }
    if !path.starts_with('/') || path.ends_with('/') {
        return refused("container path must be an absolute file path");
    }
    if path[1..]
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return refused("container path must not contain relative traversal");
    }
    let target = env
        .target()
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    not_loose_in_tmp(path)?;
    allowed(path, &target)?;

    let ends = path
        .match_indices('/')
        .skip(1)
        .map(|(at, _)| at)
        .chain([path.len()]);
    for end in ends {
        let part = &path[..end];
        let st = match sys::lstat(Path::new(part)) {
            Ok(st) => st,
            Err(e) if e.is_missing() => break,
            Err(e) => {
                let why = e.errno().map_or_else(|| e.to_string(), strerror);
                return refused(format!("invalid container path {path}: {why}"));
            }
        };
        if st.is_link() {
            return refused(format!("symlink not allowed in container path: {part}"));
        }
        if end == path.len() {
            if !st.is_file() {
                return refused(format!("container path is not a regular file: {path}"));
            }
        } else if !st.is_dir() {
            return refused(format!("not a directory in container path: {part}"));
        }
    }
    let real = real_path(path).to_string_lossy().into_owned();
    allowed(&real, &target)?;
    not_loose_in_tmp(&real)?;
    Ok(path.to_string())
}

pub fn saved_container(env: &Env) -> Result<Option<String>> {
    let unreadable = |e: Error| {
        let why = e.errno().map_or_else(|| e.to_string(), strerror);
        Error::Refused(format!("cannot read container config: {why}"))
    };
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let conf = sys::if_there(sys::open(&env.container_conf(), flags, 0)).map_err(unreadable)?;
    let Some(conf) = conf else { return Ok(None) };
    if !sys::fstat(conf.as_raw_fd())?.is_file() {
        return refused("container config is not a regular file");
    }
    let text = std::io::read_to_string(std::fs::File::from(conf))
        .map_err(|e| Error::Refused(format!("cannot read container config: {e}")))?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'));
    let Some(line) = line else { return Ok(None) };
    let path = line.strip_prefix("CONTAINER=").map_or(line, |value| {
        value.trim().trim_matches('"').trim_matches('\'')
    });
    check_container(env, OsStr::new(path)).map(Some)
}

/// Replaces `path` as a whole: a power cut leaves the old file or the new one.
pub fn replace_file(path: &Path, text: &str, mode: u32) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    sys::unlink_if_there(&tmp)?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
    let file = sys::open(&tmp, flags, mode)?;
    let done = (|| {
        sys::fchmod(file.as_raw_fd(), mode)?;
        sys::write_all(file.as_raw_fd(), text.as_bytes())?;
        sys::fsync(file.as_raw_fd())?;
        std::fs::rename(&tmp, path).map_err(on(path))
    })();
    if done.is_err() {
        let _ = sys::unlink_if_there(&tmp);
    }
    done
}

pub fn save_container(env: &Env, raw: &OsStr) -> Result<String> {
    let path = check_container(env, raw)?;
    if path == IMAGE {
        forget_container(env)?;
        return Ok(path);
    }
    make_dirs(&env.state_dir(), 0o755)?;
    replace_file(&env.container_conf(), &format!("CONTAINER={path}\n"), 0o644)?;
    Ok(path)
}

pub fn forget_container(env: &Env) -> Result<()> {
    sys::unlink_if_there(&env.container_conf())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    pub path: String,
    /// Named on the command line or saved, so a missing file is a drive that is not there.
    pub explicit: bool,
}

impl Container {
    pub fn resolve(env: &Env, cli: Option<&OsStr>) -> Result<Self> {
        let (path, explicit) = match cli {
            Some(raw) => (check_container(env, raw)?, true),
            None => match saved_container(env)? {
                Some(path) => (path, true),
                None => (check_container(env, OsStr::new(IMAGE))?, false),
            },
        };
        Ok(Self { path, explicit })
    }

    pub fn external(&self) -> bool {
        self.path != IMAGE
    }

    pub fn exists(&self) -> bool {
        Path::new(&self.path).exists()
    }

    pub fn missing(&self) -> String {
        if self.explicit || self.external() {
            format!("backing container missing or unplugged: {}", self.path)
        } else {
            "no vault. Create one first".into()
        }
    }

    pub fn check_file(&self, missing: &str) -> Result<()> {
        let path = &self.path;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let file = match sys::open(Path::new(path), flags, 0) {
            Ok(file) => file,
            Err(e) => {
                return refused(match e.errno() {
                    Some(libc::ENOENT) => missing.to_string(),
                    Some(libc::ELOOP) => format!("symlink not allowed in container path: {path}"),
                    errno => {
                        let why = errno.map_or_else(|| e.to_string(), strerror);
                        format!("cannot open container {path}: {why}")
                    }
                })
            }
        };
        if !sys::fstat(file.as_raw_fd())?.is_file() {
            return refused(format!("container path is not a regular file: {path}"));
        }
        Ok(())
    }
}
