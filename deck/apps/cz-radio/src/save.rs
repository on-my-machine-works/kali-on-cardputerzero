//! JSONL and CSV captures in the captures directory.

use std::collections::VecDeque;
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
        let _ = fs::remove_file(&path);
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
) -> Result<PathBuf, SaveError> {
    let stamp = cz_kit::system::stamp(now_unix);
    let filename = format!("ism_{freq_slug}_{stamp}.jsonl");
    let mut body = String::new();
    for line in lines {
        body.push_str(line);
        body.push('\n');
    }
    write_capture_at(
        cz_kit::system::try_captures_dir("radio"),
        &filename,
        body.as_bytes(),
        atomic_write_private,
    )
}

pub fn save_sweep_csv(
    band_slug: &str,
    now_unix: u64,
    csv_body: &str,
) -> Result<PathBuf, SaveError> {
    let stamp = cz_kit::system::stamp(now_unix);
    let filename = format!("sweep_{band_slug}_{stamp}.csv");
    write_capture_at(
        cz_kit::system::try_captures_dir("radio"),
        &filename,
        csv_body.as_bytes(),
        atomic_write_private,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn vault_locked_and_eperm_return_vault_locked_without_fallback() {
        let err = write_capture_at(
            Err(CapturePathError::VaultLocked),
            "ism_433_92m.jsonl",
            b"{}\n",
            |_, _| panic!("must not write when vault is locked"),
        )
        .unwrap_err();
        assert_eq!(err, SaveError::VaultLocked);
        assert_eq!(err.user_message(), cz_hub::vault::LOCKED);

        let tmp = std::env::temp_dir().join(format!("cz-radio-eperm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let err = write_capture_at(Ok(tmp.clone()), "sweep_433m.csv", b"a,b\n", |_, _| {
            Err(io::Error::from_raw_os_error(libc::EPERM))
        })
        .unwrap_err();
        assert_eq!(err, SaveError::VaultLocked);
        assert!(!tmp.join("sweep_433m.csv").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn writes_private_jsonl_and_csv_when_unlocked() {
        let tmp = std::env::temp_dir().join(format!("cz-radio-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let p1 = write_capture_at(
            Ok(tmp.clone()),
            "ism_433_92m_20261222-102030.jsonl",
            b"{\"model\":\"Test\"}\n",
            atomic_write_private,
        )
        .unwrap();
        let p2 = write_capture_at(
            Ok(tmp.clone()),
            "sweep_433m_20261222-102030.csv",
            b"bar,freq_hz,live_db,peak_db\n",
            atomic_write_private,
        )
        .unwrap();
        assert_eq!(fs::metadata(&p1).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&p2).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&p1).unwrap(), "{\"model\":\"Test\"}\n");
        let _ = fs::remove_dir_all(&tmp);
    }
}
