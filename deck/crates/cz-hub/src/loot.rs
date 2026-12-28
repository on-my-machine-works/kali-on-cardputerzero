use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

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

fn current_vault_state() -> crate::vault::State {
    if let Ok(v) = std::env::var("CZ_MOCK_VAULT") {
        match v.trim().to_ascii_lowercase().as_str() {
            "open" | "unlocked" => return crate::vault::State::Open,
            "locked" => return crate::vault::State::Locked,
            "off" | "unconfigured" => return crate::vault::State::Off,
            _ => {}
        }
    }
    crate::vault::state()
}

pub fn captures_base() -> PathBuf {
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
    if let Some(dir) = std::env::var_os("CZ_LOOT_TMPFS_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    // SAFETY: `getuid` has no preconditions or failure modes.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/run/user/{uid}/cz-loot"))
}

pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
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
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut out = String::new();
    f.read_to_string(&mut out)?;
    Ok(out)
}

/// Atomically write `bytes` to `dir/filename` with `0700` dir and `0600` file
/// permissions, refusing symlinks and fsyncing both file and parent directory.
pub fn atomic_write_private(dir: &Path, filename: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    ensure_private_dir(dir)?;
    let final_path = dir.join(filename);
    if let Ok(meta) = fs::symlink_metadata(&final_path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
    }
    let tmp = dir.join(format!(".{filename}.tmp.{}", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, &final_path)?;
        fs::set_permissions(&final_path, fs::Permissions::from_mode(0o600))?;
        if let Ok(d) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(dir)
        {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(final_path)
}

pub fn current_mode() -> StorageMode {
    let mocked = std::env::var_os("CZ_MOCK_VAULT").is_some();
    let captures_set = std::env::var_os("CZ_CAPTURES_DIR").is_some_and(|s| !s.is_empty());
    if captures_set && !mocked {
        return StorageMode::Local;
    }
    match current_vault_state() {
        crate::vault::State::Off => StorageMode::Local,
        crate::vault::State::Open if mocked || crate::vault::check().is_ok() => StorageMode::Vault,
        crate::vault::State::Open | crate::vault::State::Locked => StorageMode::TmpfsFallback,
    }
}

pub fn is_vault_locked() -> bool {
    current_mode() == StorageMode::TmpfsFallback
}

pub fn resolve(app_subdir: &str) -> io::Result<LootDir> {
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
