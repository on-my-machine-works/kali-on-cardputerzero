use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::loot::{self, StorageMode};
use crate::mfc_codec::is_builtin_public_key;
use crate::nfc_deep::DEFAULT_MFC_KEYS;

pub const MAX_USER_KEYS: usize = 64;
pub const MAX_KEYRING_FILE_BYTES: usize = 64 * 1024;
pub const MAX_KEYRING_LINE_BYTES: usize = 256;
pub const KEYRING_FILE: &str = "known_keys.txt";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyringParseReport {
    pub keys: Vec<[u8; 6]>,
    pub malformed_lines: usize,
    pub duplicate_lines: usize,
    pub capped_lines: usize,
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_12_hex(bytes: &[u8]) -> Option<[u8; 6]> {
    if bytes.len() != 12 {
        return None;
    }
    let mut out = [0u8; 6];
    for i in 0..6 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn trim_ascii(mut slice: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = slice.split_first() {
        if first.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = slice.split_last() {
        if last.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    slice
}

/// Error counts never retain raw line text so malformed input cannot leak key material.
pub fn parse_keyring_bytes(raw: &[u8]) -> KeyringParseReport {
    let mut rep = KeyringParseReport::default();
    for raw_line in raw.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let pre_comment = match line.iter().position(|&b| b == b'#') {
            Some(idx) => &line[..idx],
            None => line,
        };
        let trimmed = trim_ascii(pre_comment);
        if trimmed.is_empty() {
            continue;
        }
        if pre_comment.len() > MAX_KEYRING_LINE_BYTES {
            rep.malformed_lines += 1;
            continue;
        }
        let Some(key) = decode_12_hex(trimmed) else {
            rep.malformed_lines += 1;
            continue;
        };
        if rep.keys.contains(&key) {
            rep.duplicate_lines += 1;
        } else if rep.keys.len() < MAX_USER_KEYS {
            rep.keys.push(key);
        } else {
            rep.capped_lines += 1;
        }
    }
    rep
}

/// Error strings are static so rejected keyboard input is never echoed into toasts or logs.
pub fn parse_user_key_input(input: &str) -> Result<[u8; 6], &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter 12 hex digits");
    }
    if trimmed.len() > 32 {
        return Err("Input too long (need 12 hex digits)");
    }
    let body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .filter(|rest| rest.len() == 12)
        .unwrap_or(trimmed);

    if body.len() == 12 {
        return decode_12_hex(body.as_bytes()).ok_or("Need 12 hex digits (0-9, A-F)");
    }

    for sep in [' ', ':', '-'] {
        if body.contains(sep) {
            let mut out = [0u8; 6];
            let mut count = 0usize;
            for part in body.split(sep) {
                if part.is_empty() && sep == ' ' {
                    continue;
                }
                if count >= 6 || part.len() != 2 {
                    return Err("Need 6 hex byte pairs (12 hex digits)");
                }
                let b = part.as_bytes();
                let (Some(hi), Some(lo)) = (hex_nibble(b[0]), hex_nibble(b[1])) else {
                    return Err("Need 12 hex digits (0-9, A-F)");
                };
                out[count] = (hi << 4) | lo;
                count += 1;
            }
            if count == 6 {
                return Ok(out);
            }
            return Err("Need 6 hex byte pairs (12 hex digits)");
        }
    }

    Err("Need 12 hex digits (6 bytes)")
}

pub fn format_masked_user_key(index: usize, key: &[u8; 6]) -> String {
    format!("#{:02}  ********{:02X}{:02X}", index + 1, key[4], key[5])
}

pub fn serialize_keyring(keys: &[[u8; 6]]) -> String {
    let mut out = String::from("# cz-nfc user known MIFARE Classic keys (12 hex digits per line)\n");
    for k in keys.iter().take(MAX_USER_KEYS) {
        use std::fmt::Write as _;
        let _ = writeln!(
            out,
            "{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
            k[0], k[1], k[2], k[3], k[4], k[5]
        );
    }
    out
}

enum ReadFileOutcome {
    Missing,
    SkippedNonRegular,
    Bytes { data: Vec<u8>, truncated: bool },
}

fn read_bounded_keyfile(path: &Path, skip_non_regular: bool) -> io::Result<ReadFileOutcome> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(ReadFileOutcome::Missing),
        Err(e) if skip_non_regular && e.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(ReadFileOutcome::SkippedNonRegular);
        }
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(ErrorKind::PermissionDenied.into());
    }
    if !meta.is_file() {
        if skip_non_regular {
            return Ok(ReadFileOutcome::SkippedNonRegular);
        }
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut data = Vec::new();
    file.take(MAX_KEYRING_FILE_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    let truncated = data.len() > MAX_KEYRING_FILE_BYTES;
    if truncated {
        data.truncate(MAX_KEYRING_FILE_BYTES);
    }
    Ok(ReadFileOutcome::Bytes { data, truncated })
}

/// Matches `known_keys-<N>.txt` copies left when `cz-vault` adopts RAM files on unlock.
fn is_adopted_keyring_copy(name: &str) -> bool {
    name.strip_prefix("known_keys-")
        .and_then(|s| s.strip_suffix(".txt"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn is_extra_dict_file(name: &str) -> bool {
    !name.starts_with('.')
        && Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("keys"))
}

fn merge_unique_keys(dst: &mut Vec<[u8; 6]>, src: &[[u8; 6]]) {
    for &k in src {
        if !is_builtin_public_key(&k) && !dst.contains(&k) && dst.len() < MAX_USER_KEYS {
            dst.push(k);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedKeyring {
    pub managed_keys: Vec<[u8; 6]>,
    pub dict_keys: Vec<[u8; 6]>,
    pub malformed_lines: usize,
    pub mode: Option<StorageMode>,
}

impl LoadedKeyring {
    pub fn all_user_keys(&self) -> Vec<[u8; 6]> {
        let mut all = self.managed_keys.clone();
        merge_unique_keys(&mut all, &self.dict_keys);
        all
    }

    pub fn builtin_count(&self) -> usize {
        DEFAULT_MFC_KEYS.len()
    }
}

#[derive(Clone, Debug)]
pub struct MfcKeyStore {
    pub kept: PathBuf,
    pub ram: PathBuf,
}

impl MfcKeyStore {
    pub fn for_app(app_subdir: &str) -> Self {
        Self {
            kept: loot::captures_base().join(app_subdir),
            ram: loot::tmpfs_base().join(app_subdir),
        }
    }

    pub fn with_dirs(kept: PathBuf, ram: PathBuf) -> Self {
        Self { kept, ram }
    }

    fn read_extra_dicts(dir: &Path, malformed: &mut usize) -> Vec<[u8; 6]> {
        let Ok(meta) = fs::symlink_metadata(dir) else {
            return Vec::new();
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                is_extra_dict_file(&name.to_string_lossy()).then(|| e.path())
            })
            .collect();
        paths.sort();
        let mut out = Vec::new();
        for p in paths {
            if let Ok(ReadFileOutcome::Bytes { data, .. }) = read_bounded_keyfile(&p, true) {
                let rep = parse_keyring_bytes(&data);
                *malformed += rep.malformed_lines;
                merge_unique_keys(&mut out, &rep.keys);
            }
        }
        out
    }

    pub fn load(&self, mode: StorageMode) -> io::Result<LoadedKeyring> {
        let mut malformed = 0usize;
        if mode == StorageMode::TmpfsFallback {
            let ram_path = self.ram.join(KEYRING_FILE);
            let mut managed = Vec::new();
            match read_bounded_keyfile(&ram_path, false)? {
                ReadFileOutcome::Missing => {}
                ReadFileOutcome::SkippedNonRegular => {
                    return Err(io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
                }
                ReadFileOutcome::Bytes { data, .. } => {
                    let rep = parse_keyring_bytes(&data);
                    malformed += rep.malformed_lines;
                    merge_unique_keys(&mut managed, &rep.keys);
                }
            }
            let dict_keys = Self::read_extra_dicts(&self.ram, &mut malformed);
            return Ok(LoadedKeyring {
                managed_keys: managed,
                dict_keys,
                malformed_lines: malformed,
                mode: Some(mode),
            });
        }

        let primary_path = self.kept.join(KEYRING_FILE);
        let mut managed = Vec::new();
        let (before_bytes, primary_exists) = match read_bounded_keyfile(&primary_path, false)? {
            ReadFileOutcome::Missing => (Vec::new(), false),
            ReadFileOutcome::SkippedNonRegular => {
                return Err(io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
            }
            ReadFileOutcome::Bytes { data, .. } => {
                let rep = parse_keyring_bytes(&data);
                malformed += rep.malformed_lines;
                merge_unique_keys(&mut managed, &rep.keys);
                (data, true)
            }
        };

        let mut adopt_candidates = vec![self.ram.join(KEYRING_FILE)];
        if let Ok(entries) = fs::read_dir(&self.kept) {
            let mut adopted: Vec<PathBuf> = entries
                .flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(is_adopted_keyring_copy)
                        .then(|| e.path())
                })
                .collect();
            adopted.sort();
            adopt_candidates.extend(adopted);
        }

        let mut removable = Vec::new();
        for cand in adopt_candidates {
            if let ReadFileOutcome::Bytes { data, truncated } = read_bounded_keyfile(&cand, true)? {
                let rep = parse_keyring_bytes(&data);
                malformed += rep.malformed_lines;
                let before_len = managed.len();
                merge_unique_keys(&mut managed, &rep.keys);
                let all_accounted = rep.capped_lines == 0
                    && rep.malformed_lines == 0
                    && (rep.keys.iter().all(|k| managed.contains(k) || is_builtin_public_key(k)));
                let _ = before_len;
                if !truncated && all_accounted {
                    removable.push(cand);
                }
            }
        }

        if !removable.is_empty() && !managed.is_empty() {
            let serialized = serialize_keyring(&managed);
            if !primary_exists || serialized.as_bytes() != before_bytes.as_slice() {
                crate::atomic_write_private(&self.kept, KEYRING_FILE, serialized.as_bytes())?;
            }
            if fs::symlink_metadata(&primary_path).is_ok_and(|m| m.is_file()) {
                for cand in removable {
                    let _ = fs::remove_file(cand);
                }
            }
        }

        let dict_keys = Self::read_extra_dicts(&self.kept, &mut malformed);
        Ok(LoadedKeyring {
            managed_keys: managed,
            dict_keys,
            malformed_lines: malformed,
            mode: Some(mode),
        })
    }

    pub fn save_managed(&self, mode: StorageMode, managed_keys: &[[u8; 6]]) -> io::Result<PathBuf> {
        let dir = if mode == StorageMode::TmpfsFallback {
            &self.ram
        } else {
            &self.kept
        };
        let mut clean = Vec::with_capacity(managed_keys.len().min(MAX_USER_KEYS));
        merge_unique_keys(&mut clean, managed_keys);
        let text = serialize_keyring(&clean);
        crate::atomic_write_private(dir, KEYRING_FILE, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn parser_handles_comments_malformed_odd_hex_non_utf8_oversized_and_cap() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"# Comment with non-UTF8 \xFF\xFE bytes is ignored\n\n");
        raw.extend_from_slice(b"  112233445566  # valid key 1\r\n");
        raw.extend_from_slice(b"112233445566 # duplicate key 1\n");
        raw.extend_from_slice(b"aabbccddeeff\n");
        raw.extend_from_slice(b"11223344556\n");
        raw.extend_from_slice(b"1122334455667\n");
        raw.extend_from_slice(b"1122334455GG\n");
        raw.extend_from_slice(b"\x80\xFF1122334455\n");
        raw.extend_from_slice(&vec![b'A'; MAX_KEYRING_LINE_BYTES + 12]);
        raw.push(b'\n');
        for i in 0..(MAX_USER_KEYS + 5) {
            let line = format!("99887766{:04X}\n", i);
            raw.extend_from_slice(line.as_bytes());
        }

        let rep = parse_keyring_bytes(&raw);
        assert_eq!(rep.keys.len(), MAX_USER_KEYS);
        assert_eq!(rep.keys[0], [0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
        assert_eq!(rep.keys[1], [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(rep.duplicate_lines, 1);
        assert_eq!(rep.malformed_lines, 5);
        assert_eq!(rep.capped_lines, 7);

        assert_eq!(
            parse_user_key_input("a1b2c3d4e5f6").unwrap(),
            [0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]
        );
        assert_eq!(
            parse_user_key_input("A1:B2:C3:D4:E5:F6").unwrap(),
            [0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]
        );
        assert_eq!(
            parse_user_key_input("A1 B2 C3 D4 E5 F6").unwrap(),
            [0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]
        );
        for bad in ["", "CAFEBABE123", "SECRET123456", "11:22:33:44:55"] {
            let err = parse_user_key_input(bad).unwrap_err();
            assert!(!err.contains("CAFE") && !err.contains("SECRET"), "{err}");
        }
        let masked = format_masked_user_key(0, &[0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE]);
        assert!(!masked.contains("DEAD") && !masked.contains("BEEF"));
        assert!(masked.ends_with("CAFE"));
    }

    #[test]
    fn vault_locked_tmpfs_isolation_and_unlock_adoption_compaction() {
        let base = std::env::temp_dir().join(format!("cz-nfc-keyring-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let store = MfcKeyStore::with_dirs(base.join("vault/cz-nfc"), base.join("tmpfs/cz-nfc"));

        let k1 = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        let k2 = [0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC];
        let k3 = [0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54];
        let k_dict = [0x13, 0x57, 0x9B, 0xDF, 0x24, 0x68];

        let p_ram = store
            .save_managed(StorageMode::TmpfsFallback, &[k1])
            .unwrap();
        assert!(!store.kept.exists(), "vault directory untouched while locked");
        assert_eq!(fs::metadata(&store.ram).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&p_ram).unwrap().permissions().mode() & 0o777, 0o600);
        let loaded_locked = store.load(StorageMode::TmpfsFallback).unwrap();
        assert_eq!(loaded_locked.managed_keys, vec![k1]);

        store.save_managed(StorageMode::Vault, &[k2]).unwrap();
        fs::write(store.kept.join("known_keys-1.txt"), "112233445566\n").unwrap();
        store.save_managed(StorageMode::TmpfsFallback, &[k3]).unwrap();
        fs::write(store.kept.join("office.keys"), "# badge dict\n13579BDF2468\n").unwrap();

        let victim = base.join("victim.txt");
        fs::write(&victim, "223344556677\n").unwrap();
        symlink(&victim, store.kept.join("known_keys-2.txt")).unwrap();

        let unlocked = store.load(StorageMode::Vault).unwrap();
        assert_eq!(unlocked.managed_keys, vec![k2, k3, k1]);
        assert_eq!(unlocked.dict_keys, vec![k_dict]);
        assert_eq!(unlocked.all_user_keys(), vec![k2, k3, k1, k_dict]);
        assert!(!store.ram.join(KEYRING_FILE).exists(), "RAM copy compacted");
        assert!(!store.kept.join("known_keys-1.txt").exists(), "adopted copy compacted");
        assert!(victim.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
