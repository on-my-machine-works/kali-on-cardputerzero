use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const VAULT_LOCKED_BANNER: &str = "[VAULT LOCKED: TMPFS ONLY]";

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageMode {
    Vault,
    Local,
    TmpfsFallback,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LootDir {
    pub path: PathBuf,
    pub mode: StorageMode,
}

impl LootDir {
    pub fn banner(&self) -> Option<&'static str> {
        matches!(self.mode, StorageMode::TmpfsFallback).then_some(VAULT_LOCKED_BANNER)
    }
}

impl StorageMode {
    pub fn label(self) -> &'static str {
        match self {
            StorageMode::Vault => "VAULT",
            StorageMode::Local => "SD",
            StorageMode::TmpfsFallback => "TMP",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            StorageMode::Vault => "Vault (encrypted)",
            StorageMode::Local => "SD card (not encrypted)",
            StorageMode::TmpfsFallback => "Temp RAM (vault locked)",
        }
    }

    pub fn saved(self) -> &'static str {
        match self {
            StorageMode::Vault => "Saved to Vault",
            StorageMode::Local => "Saved to SD card",
            StorageMode::TmpfsFallback => "Saved to temp RAM",
        }
    }
}

fn real_mode() -> StorageMode {
    use crate::vault::{check, state, State};
    match state() {
        State::Off => StorageMode::Local,
        State::Open if check().is_ok() => StorageMode::Vault,
        _ => StorageMode::TmpfsFallback,
    }
}

pub fn captures_base() -> PathBuf {
    if real_mode() != StorageMode::Local {
        return PathBuf::from("/home/kali/captures");
    }
    if let Some(dir) = std::env::var_os("CZ_CAPTURES_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/kali"));
    home.join("captures")
}

pub fn tmpfs_base() -> PathBuf {
    if cfg!(debug_assertions) && real_mode() == StorageMode::Local {
        if let Some(dir) = std::env::var_os("CZ_LOOT_TMPFS_DIR").filter(|v| !v.is_empty()) {
            return dir.into();
        }
    }
    runtime().join("cz-loot")
}

fn runtime() -> PathBuf {
    PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }))
}

fn pinned(file: &fs::File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn open_dir(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY).open(path)
}

fn check_ram(dir: &fs::File) -> io::Result<()> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: dir stays open and fstatfs initializes info on success.
    if unsafe { libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let meta = dir.metadata()?;
    if unsafe { info.assume_init().f_type } != libc::TMPFS_MAGIC
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o022 != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn ram_dir(path: &Path) -> io::Result<fs::File> {
    let base = runtime();
    let tail = path.strip_prefix(&base).map_err(|_| io::ErrorKind::PermissionDenied)?;
    let mut dir = open_dir(Path::new("/run"))?;
    for part in ["user", base.file_name().unwrap().to_str().unwrap()] {
        dir = open_dir(&pinned(&dir).join(part))?;
    }
    check_ram(&dir)?;
    for part in tail.components() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let next = pinned(&dir).join(name);
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&next) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        dir = open_dir(&next)?;
        check_ram(&dir)?;
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    if real_mode() == StorageMode::TmpfsFallback || path.starts_with(runtime().join("cz-loot")) {
        return ram_dir(path).map(drop);
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
    }
    fs::create_dir_all(path)?;
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn read_nofollow_to_string(path: &Path) -> io::Result<String> {
    let mut f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
    let mut out = String::new();
    f.read_to_string(&mut out)?;
    Ok(out)
}

/// Atomically write `bytes` to `dir/filename` with `0700` dir and `0600` file
/// permissions, refusing symlinks and fsyncing both file and parent directory.
pub fn atomic_write_private(dir: &Path, filename: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    if Path::new(filename).file_name() != Some(filename.as_ref()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parent = if real_mode() == StorageMode::TmpfsFallback
        || dir.starts_with(runtime().join("cz-loot"))
    {
        ram_dir(dir)?
    } else {
        ensure_private_dir(dir)?;
        open_dir(dir)?
    };
    let base = pinned(&parent);
    let to = base.join(filename);
    if to.is_symlink() {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = base.join(format!(".{filename}.tmp.{}.{id}", std::process::id()));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let result = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, &to)?;
        parent.sync_all()?;
        Ok(dir.join(filename))
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn current_mode() -> StorageMode {
    let mode = real_mode();
    if mode != StorageMode::Local {
        return mode;
    }
    match std::env::var("CZ_MOCK_VAULT").unwrap_or_default().as_str() {
        "locked" => StorageMode::TmpfsFallback,
        "open" | "unlocked" => StorageMode::Vault,
        _ => mode,
    }
}

pub fn is_vault_locked() -> bool {
    current_mode() == StorageMode::TmpfsFallback
}

pub fn resolve(app_subdir: &str) -> io::Result<LootDir> {
    if Path::new(app_subdir).file_name() != Some(app_subdir.as_ref()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mode = current_mode();
    let path = match mode {
        StorageMode::TmpfsFallback => tmpfs_base().join(app_subdir),
        StorageMode::Vault | StorageMode::Local => crate::session::captures_path(
            &captures_base(),
            crate::session::active_session().as_deref(),
            app_subdir,
        ),
    };
    ensure_private_dir(&path)?;
    Ok(LootDir { path, mode })
}

/// Earlier files saved outside the active session remain browsable.
pub fn outside_session(app_subdir: &str, dir: &LootDir) -> Option<PathBuf> {
    let shared = captures_base().join(app_subdir);
    (dir.mode != StorageMode::TmpfsFallback && shared != dir.path).then_some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn rejects_disk_and_escapes() {
        let dir = open_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert!(check_ram(&dir).is_err());
        assert!(ram_dir(Path::new("/tmp")).is_err());
        assert!(resolve("../escape").is_err());
        assert!(atomic_write_private(Path::new("/tmp"), "../escape", b"").is_err());
    }

    #[test]
    fn atomic_write_refuses_symlinks_and_enforces_private_modes() {
        let base = std::env::temp_dir().join(format!("cz-hub-loot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let dir = base.join("cz-bt");
        let p = atomic_write_private(&dir, "bt_devices_1.txt", b"MAC\n").unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);

        let victim = base.join("victim.txt");
        fs::write(&victim, b"keep").unwrap();
        let link = dir.join("link.txt");
        symlink(&victim, &link).unwrap();
        let err = atomic_write_private(&dir, "link.txt", b"overwrite").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert!(read_nofollow_to_string(&link).is_err());

        let _ = fs::remove_dir_all(&base);
    }
}
