use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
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

fn current_vault_state() -> cz_hub::vault::State {
    if let Ok(v) = std::env::var("CZ_MOCK_VAULT") {
        match v.trim().to_ascii_lowercase().as_str() {
            "open" | "unlocked" => return cz_hub::vault::State::Open,
            "locked" => return cz_hub::vault::State::Locked,
            "off" | "unconfigured" => return cz_hub::vault::State::Off,
            _ => {}
        }
    }
    cz_hub::vault::state()
}

fn captures_base() -> PathBuf {
    if let Some(dir) = std::env::var_os("CZ_CAPTURES_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/kali"));
    home.join("captures")
}

fn tmpfs_base() -> PathBuf {
    if let Some(dir) = std::env::var_os("CZ_LOOT_TMPFS_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    // SAFETY: `getuid` has no preconditions or failure modes.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/run/user/{uid}/cz-loot"))
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Atomically write `bytes` to `dir/filename` with `0700` dir and `0600` file
/// permissions, fsyncing both file and parent directory before returning.
pub fn atomic_write_private(dir: &Path, filename: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    ensure_private_dir(dir)?;
    let tmp = dir.join(format!(".{filename}.tmp.{}", std::process::id()));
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
    let final_path = dir.join(filename);
    fs::rename(&tmp, &final_path)?;
    fs::set_permissions(&final_path, fs::Permissions::from_mode(0o600))?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(final_path)
}

fn current_mode() -> StorageMode {
    let mocked = std::env::var_os("CZ_MOCK_VAULT").is_some();
    let captures_set = std::env::var_os("CZ_CAPTURES_DIR").is_some_and(|s| !s.is_empty());
    if captures_set && !mocked {
        return StorageMode::Local;
    }
    match current_vault_state() {
        cz_hub::vault::State::Off => StorageMode::Local,
        cz_hub::vault::State::Open if mocked || cz_hub::vault::check().is_ok() => {
            StorageMode::Vault
        }
        cz_hub::vault::State::Open | cz_hub::vault::State::Locked => StorageMode::TmpfsFallback,
    }
}

pub fn resolve(app_subdir: &str) -> io::Result<LootDir> {
    let mode = current_mode();
    let path = match mode {
        StorageMode::TmpfsFallback => tmpfs_base().join(app_subdir),
        StorageMode::Vault | StorageMode::Local => cz_hub::session::captures_path(
            &captures_base(),
            cz_hub::session::active_session().as_deref(),
            app_subdir,
        ),
    };
    ensure_private_dir(&path)?;
    Ok(LootDir { path, mode })
}

/// Files saved before the session are there.
pub fn outside_session(app_subdir: &str, dir: &LootDir) -> Option<PathBuf> {
    let shared = captures_base().join(app_subdir);
    (dir.mode != StorageMode::TmpfsFallback && shared != dir.path).then_some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_LOCK;

    #[test]
    fn vault_states_resolve_with_tmpfs_fallback() {
        let _g = ENV_LOCK.lock().unwrap();
        let base = std::env::temp_dir().join(format!("cz-cap-loot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cap = base.join("captures");
        let tmpfs = base.join("tmpfs");
        std::env::set_var("CZ_CAPTURES_DIR", &cap);
        std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmpfs);
        let hub = base.join("hub.json");
        std::env::set_var("CZ_HUB_PATH", &hub);

        std::env::set_var("CZ_MOCK_VAULT", "off");
        let local = resolve("cz-wardrive").unwrap();
        assert_eq!(local.mode, StorageMode::Local);
        assert_eq!(local.banner(), None);
        assert_eq!(local.path, cap.join("cz-wardrive"));

        std::env::set_var("CZ_MOCK_VAULT", "open");
        let vault = resolve("cz-wardrive").unwrap();
        assert_eq!(vault.mode, StorageMode::Vault);
        assert_eq!(vault.banner(), None);
        assert_eq!(vault.path, cap.join("cz-wardrive"));

        assert_eq!(
            [&local, &vault].map(|d| (d.mode.label(), d.mode.saved())),
            [("SD", "Saved to SD card"), ("VAULT", "Saved to Vault")],
            "only an open vault is called one"
        );

        fs::write(
            &hub,
            r#"{"version":1,"updated_at":0,"active_session":"ops-1","recent_targets":[]}"#,
        )
        .unwrap();
        let session = resolve("cz-nfc").unwrap();
        assert_eq!(session.path, cap.join("sessions/ops-1/artifacts/cz-nfc"));
        assert_eq!(session.mode, StorageMode::Vault);
        assert_eq!(
            outside_session("cz-nfc", &session),
            Some(cap.join("cz-nfc")),
            "earlier files stay readable"
        );
        assert_eq!(outside_session("cz-wardrive", &vault), None);

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        let fb = resolve("cz-wardrive").unwrap();
        assert_eq!(fb.mode, StorageMode::TmpfsFallback);
        assert_eq!(fb.banner(), Some(VAULT_LOCKED_BANNER));
        assert_eq!(fb.path, tmpfs.join("cz-wardrive"));
        assert_eq!(
            fs::metadata(&fb.path).unwrap().permissions().mode() & 0o777,
            0o700
        );

        std::env::remove_var("CZ_MOCK_VAULT");
        std::env::remove_var("CZ_CAPTURES_DIR");
        std::env::remove_var("CZ_LOOT_TMPFS_DIR");
        std::env::remove_var("CZ_HUB_PATH");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn atomic_write_private_enforces_modes_and_cleans_tmp() {
        let dir = std::env::temp_dir().join(format!("cz-cap-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = atomic_write_private(&dir, "secret.json", b"{\"ok\":true}\n").unwrap();
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&p).unwrap(), "{\"ok\":true}\n");
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().filter_map(Result::ok).collect();
        assert_eq!(entries.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
