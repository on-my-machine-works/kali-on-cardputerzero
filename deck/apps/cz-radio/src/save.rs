//! JSONL and CSV captures routed through `cz_cap::loot` (`~/captures/cz-radio` or RAM `cz-loot`).

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};

use cz_cap::loot::{self, LootDir};
use cz_kit::system::CapturePathError;

pub const CAPTURES_SUBDIR: &str = "cz-radio";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    VaultLocked,
    Io(String),
}

impl SaveError {
    pub fn user_message(&self) -> String {
        match self {
            Self::VaultLocked => cz_hub::vault::LOCKED.into(),
            Self::Io(msg) => msg.clone(),
        }
    }
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.user_message())
    }
}

impl std::error::Error for SaveError {}

fn atomic_write_at(path: &Path, body: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent dir"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))?;
    cz_cap::atomic_write_private(parent, name, body).map(drop)
}

/// Takes the directory and the writer as arguments, so tests can inject errors.
pub fn write_capture_at<F>(
    dir_result: Result<PathBuf, CapturePathError>,
    filename: &str,
    body: &[u8],
    write_fn: F,
) -> Result<PathBuf, SaveError>
where
    F: FnOnce(&Path, &[u8]) -> io::Result<()>,
{
    let dir = match dir_result {
        Ok(d) => d,
        Err(CapturePathError::VaultLocked) => return Err(SaveError::VaultLocked),
        Err(CapturePathError::InvalidSubdir(s)) => {
            return Err(SaveError::Io(format!("invalid capture dir: {s}")));
        }
        Err(CapturePathError::Io(e)) => {
            return if cz_kit::system::is_vault_locked_error(&e) {
                Err(SaveError::VaultLocked)
            } else {
                Err(SaveError::Io(e.to_string()))
            };
        }
    };
    let path = dir.join(filename);
    if let Err(err) = write_fn(&path, body) {
        let _ = std::fs::remove_file(&path);
        return if cz_kit::system::is_vault_locked_error(&err) {
            Err(SaveError::VaultLocked)
        } else {
            Err(SaveError::Io(err.to_string()))
        };
    }
    Ok(path)
}

pub fn save_ism_jsonl(
    freq_slug: &str,
    now_unix: u64,
    lines: &VecDeque<String>,
) -> Result<(PathBuf, LootDir), SaveError> {
    let stamp = cz_kit::system::stamp(now_unix);
    let filename = format!("ism_{freq_slug}_{stamp}.jsonl");
    let mut body = String::new();
    for line in lines {
        body.push_str(line);
        body.push('\n');
    }
    let dir = loot::resolve(CAPTURES_SUBDIR).map_err(|e| SaveError::Io(e.to_string()))?;
    let path =
        write_capture_at(Ok(dir.path.clone()), &filename, body.as_bytes(), atomic_write_at)?;
    Ok((path, dir))
}

pub fn save_sweep_csv(
    band_slug: &str,
    now_unix: u64,
    csv_body: &str,
) -> Result<(PathBuf, LootDir), SaveError> {
    let stamp = cz_kit::system::stamp(now_unix);
    let filename = format!("sweep_{band_slug}_{stamp}.csv");
    let dir = loot::resolve(CAPTURES_SUBDIR).map_err(|e| SaveError::Io(e.to_string()))?;
    let path =
        write_capture_at(Ok(dir.path.clone()), &filename, csv_body.as_bytes(), atomic_write_at)?;
    Ok((path, dir))
}

pub fn save_single_summary(
    stem: &str,
    now_unix: u64,
    body: &[u8],
) -> Result<(PathBuf, LootDir), SaveError> {
    let stamp = cz_kit::system::stamp(now_unix);
    let filename = format!("{stem}_{stamp}.json");
    let dir = loot::resolve(CAPTURES_SUBDIR).map_err(|e| SaveError::Io(e.to_string()))?;
    let path = write_capture_at(Ok(dir.path.clone()), &filename, body, atomic_write_at)?;
    Ok((path, dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn saves_to_session_when_unlocked_and_tmpfs_when_locked_with_0600() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ENV_LOCK.lock().unwrap();

        let base = std::env::temp_dir().join(format!("cz-radio-loot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cap = base.join("captures");
        let tmp = base.join("tmp-loot");
        let hub = base.join("hub.json");
        fs::create_dir_all(&base).unwrap();
        fs::write(&hub, r#"{"active_session":"sdr-ops"}"#).unwrap();

        std::env::set_var("CZ_CAPTURES_DIR", &cap);
        std::env::set_var("CZ_LOOT_TMPFS_DIR", &tmp);
        std::env::set_var("CZ_HUB_PATH", &hub);

        let mut lines = VecDeque::new();
        lines.push_back("{\"model\":\"Test\"}".to_string());

        std::env::set_var("CZ_MOCK_VAULT", "open");
        let (p1, d1) = save_ism_jsonl("433_92m", 1_796_311_800, &lines).unwrap();
        assert_eq!(d1.mode, cz_cap::StorageMode::Vault);
        assert!(p1.starts_with(cap.join("sessions/sdr-ops/artifacts/cz-radio")));
        assert_eq!(fs::metadata(&p1).unwrap().permissions().mode() & 0o777, 0o600);

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        let (p2, d2) = save_sweep_csv("433m", 1_796_311_800, "bar,freq_hz\n").unwrap();
        assert_eq!(d2.mode, cz_cap::StorageMode::TmpfsFallback);
        assert!(p2.starts_with(tmp.join("cz-radio")));
        assert_eq!(fs::metadata(&p2).unwrap().permissions().mode() & 0o777, 0o600);

        std::env::remove_var("CZ_MOCK_VAULT");
        std::env::remove_var("CZ_CAPTURES_DIR");
        std::env::remove_var("CZ_LOOT_TMPFS_DIR");
        std::env::remove_var("CZ_HUB_PATH");
        let _ = fs::remove_dir_all(&base);
    }
}
