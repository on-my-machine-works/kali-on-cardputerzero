use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub use cz_hub::loot::*;

/// Reads a file that can come from elsewhere: no link, no pipe, and at most `max` bytes.
pub fn read_bounded_nofollow(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut buf = Vec::with_capacity(meta.len().min(max) as usize);
    (&mut f).take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        let why = format!("file exceeds {max} B limit");
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_LOCK;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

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
        let forbidden = base.join("persistent");
        std::env::set_var("CZ_CAPTURES_DIR", &forbidden);
        let fb = resolve("cz-wardrive").unwrap();
        atomic_write_private(&fb.path, "private.json", b"{}").unwrap();
        assert!(!forbidden.exists());
        assert_eq!(fs::read(tmpfs.join("cz-wardrive/private.json")).unwrap(), b"{}");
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
