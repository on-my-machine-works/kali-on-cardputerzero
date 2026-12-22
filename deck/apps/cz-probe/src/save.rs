//! JSON reports in the captures directory.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use cz_kit::system::CapturePathError;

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

fn atomic_write_private(path: &Path, body: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent dir"))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = parent.join(format!(".{name}.tmp.{}", std::process::id()));
    let res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(body)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Takes the directory and the writer as arguments, so tests can make them fail.
pub fn write_report_at<F>(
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
        let _ = fs::remove_file(&path);
        return if cz_kit::system::is_vault_locked_error(&err) {
            Err(SaveError::VaultLocked)
        } else {
            Err(SaveError::Io(err.to_string()))
        };
    }
    Ok(path)
}

/// Fails while the vault is locked. It never falls back to the plain SD card.
pub fn save_probe_report(prefix: &str, now_unix: u64, json: &str) -> Result<PathBuf, SaveError> {
    let stamp = cz_kit::system::stamp(now_unix);
    let filename = format!("{prefix}_{stamp}.json");
    write_report_at(
        cz_kit::system::try_captures_dir("probe"),
        &filename,
        json.as_bytes(),
        atomic_write_private,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn vault_locked_and_eperm_return_vault_locked_without_fallback() {
        let err = write_report_at(
            Err(CapturePathError::VaultLocked),
            "i2c_test.json",
            b"{}",
            |_, _| panic!("must not write when vault is locked"),
        )
        .unwrap_err();
        assert_eq!(err, SaveError::VaultLocked);
        assert_eq!(err.user_message(), cz_hub::vault::LOCKED);

        let tmp = std::env::temp_dir().join(format!("cz-probe-eperm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let err = write_report_at(Ok(tmp.clone()), "i2c_eperm.json", b"{}", |_, _| {
            Err(io::Error::from_raw_os_error(libc::EPERM))
        })
        .unwrap_err();
        assert_eq!(err, SaveError::VaultLocked);
        assert!(!tmp.join("i2c_eperm.json").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn writes_private_timestamped_report_when_unlocked() {
        let tmp = std::env::temp_dir().join(format!("cz-probe-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let path = write_report_at(
            Ok(tmp.clone()),
            "i2c_bus1_20261222-164500.json",
            b"{\"bus\":1}\n",
            atomic_write_private,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"bus\":1}\n");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&tmp);
    }
}
