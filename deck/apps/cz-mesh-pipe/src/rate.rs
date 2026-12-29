use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cz_cap::mesh::link::read_owned_nofollow;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MIN_INTERVAL_SECS: u64 = 60;
pub const DEFAULT_DEDUPE_SECS: u64 = 300;
pub const BURST_CAP: usize = 5;
pub const BURST_WINDOW_SECS: u64 = 600;
const MAX_STATE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    Allow,
    PassiveBlocked,
    MinIntervalWait(u64),
    DuplicateCooldown(u64),
    BurstLimited,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PipeState {
    pub enabled: bool,
    pub host: String,
    pub rate_limit_secs: u64,
    pub input_path: String,
    #[serde(default)]
    pub passive: bool,
    pub forwarded: u64,
    pub dropped: u64,
    pub last_offset: u64,
    pub last_sent_ts: Option<u64>,
    #[serde(default)]
    pub last_message_digest: String,
    pub last_error: Option<String>,
    pub dedupe_seen: BTreeMap<String, u64>,
    pub recent_sends: VecDeque<u64>,
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for b in word.to_be_bytes() {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn digest_key(key: &str) -> String {
    if is_sha256_hex(key) {
        key.to_owned()
    } else {
        sha256_hex(key.as_bytes())
    }
}

impl PipeState {
    pub fn load(path: &Path, host: &str, rate_limit_secs: u64, input_path: &str) -> Self {
        if let Ok(raw) = read_owned_nofollow(path, MAX_STATE_BYTES) {
            if let Ok(mut s) = serde_json::from_slice::<PipeState>(&raw) {
                s.host = host.to_string();
                s.rate_limit_secs = rate_limit_secs;
                s.input_path = input_path.to_string();
                if !s.last_message_digest.is_empty() && !is_sha256_hex(&s.last_message_digest) {
                    s.last_message_digest = sha256_hex(s.last_message_digest.as_bytes());
                }
                let normalized: BTreeMap<String, u64> = std::mem::take(&mut s.dedupe_seen)
                    .into_iter()
                    .map(|(k, ts)| (digest_key(&k), ts))
                    .collect();
                s.dedupe_seen = normalized;
                return s;
            }
        }
        Self {
            enabled: true,
            host: host.to_string(),
            rate_limit_secs,
            input_path: input_path.to_string(),
            ..Default::default()
        }
    }

    pub fn try_save(&self, path: &Path) -> io::Result<()> {
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
        } else {
            DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
        let dir_file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)?;
        let dir_meta = dir_file.metadata()?;
        // SAFETY: `geteuid` has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if !dir_meta.is_dir() || dir_meta.uid() != euid {
            return Err(ErrorKind::PermissionDenied.into());
        }

        let base = PathBuf::from(format!("/proc/self/fd/{}", dir_file.as_raw_fd()));
        let to = base.join(filename);
        if let Ok(meta) = fs::symlink_metadata(&to) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            if meta.uid() != euid {
                return Err(ErrorKind::PermissionDenied.into());
            }
        }

        let json = serde_json::to_vec_pretty(self)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = base.join(format!(".{filename}.tmp.{}.{seq}", std::process::id()));
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)?;
        let res = (|| {
            f.write_all(&json)?;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            f.sync_all()?;
            fs::rename(&tmp, &to)?;
            dir_file.sync_all()?;
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    pub fn save(&self, path: &Path) {
        let _ = self.try_save(path);
    }

    pub fn check(&mut self, key: &str, now_secs: u64, passive: bool) -> GateVerdict {
        self.passive = passive;
        if passive {
            return GateVerdict::PassiveBlocked;
        }
        while let Some(&ts) = self.recent_sends.front() {
            if now_secs.saturating_sub(ts) >= BURST_WINDOW_SECS {
                self.recent_sends.pop_front();
            } else {
                break;
            }
        }
        self.dedupe_seen
            .retain(|_, &mut ts| now_secs.saturating_sub(ts) < DEFAULT_DEDUPE_SECS);
        if let Some(prev) = self.last_sent_ts {
            let elapsed = now_secs.saturating_sub(prev);
            if elapsed < self.rate_limit_secs {
                return GateVerdict::MinIntervalWait(self.rate_limit_secs - elapsed);
            }
        }
        let hashed_key = digest_key(key);
        if let Some(&seen) = self.dedupe_seen.get(&hashed_key) {
            let elapsed = now_secs.saturating_sub(seen);
            if elapsed < DEFAULT_DEDUPE_SECS {
                return GateVerdict::DuplicateCooldown(DEFAULT_DEDUPE_SECS - elapsed);
            }
        }
        if self.recent_sends.len() >= BURST_CAP {
            return GateVerdict::BurstLimited;
        }
        GateVerdict::Allow
    }

    pub fn record_sent(&mut self, key: &str, msg: &str, now_secs: u64) {
        self.forwarded += 1;
        self.last_sent_ts = Some(now_secs);
        self.last_message_digest = sha256_hex(msg.as_bytes());
        self.last_error = None;
        self.dedupe_seen
            .retain(|_, &mut ts| now_secs.saturating_sub(ts) < DEFAULT_DEDUPE_SECS);
        self.dedupe_seen.insert(digest_key(key), now_secs);
        self.recent_sends.push_back(now_secs);
    }

    pub fn record_drop(&mut self, reason: impl Into<String>) {
        self.dropped += 1;
        self.last_error = Some(reason.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn sha256_matches_standard_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn enforces_passive_interval_dedupe_and_burst() {
        let mut s = PipeState {
            rate_limit_secs: 60,
            ..Default::default()
        };
        assert_eq!(s.check("aa", 100, true), GateVerdict::PassiveBlocked);
        assert_eq!(s.check("aa", 100, false), GateVerdict::Allow);
        s.record_sent("aa", "m1", 100);
        assert_eq!(s.check("bb", 120, false), GateVerdict::MinIntervalWait(40));
        assert_eq!(
            s.check("aa", 200, false),
            GateVerdict::DuplicateCooldown(200)
        );
        for i in 1..BURST_CAP {
            let t = 100 + (i as u64) * 65;
            let k = format!("k{i}");
            assert_eq!(s.check(&k, t, false), GateVerdict::Allow);
            s.record_sent(&k, "m", t);
        }
        assert_eq!(s.check("extra", 500, false), GateVerdict::BurstLimited);
        assert_eq!(s.check("after_win", 705, false), GateVerdict::Allow);
    }

    #[test]
    fn persists_only_non_reversible_digests_with_private_nofollow_writes() {
        let base = std::env::temp_dir().join(format!("cz-pipe-rate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let state_path = base.join("cz-mesh-pipe.state.json");

        let mut s = PipeState::load(&state_path, "127.0.0.1:4403", 60, "/tmp/alerts.jsonl");
        let secret_key = "DE:AD:BE:EF:CA:FE";
        let secret_msg = "[cz-wardrive] DE:AD:BE:EF:CA:FE TopSecretCorp -48dBm";
        s.record_sent(secret_key, secret_msg, 1_700_000_000);
        s.record_drop("rate-limited (30s left)");
        s.try_save(&state_path).unwrap();

        let meta = fs::symlink_metadata(&state_path).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        let raw = fs::read_to_string(&state_path).unwrap();
        assert!(!raw.contains(secret_key), "plaintext key leaked: {raw}");
        assert!(!raw.contains("TopSecretCorp"), "plaintext ssid leaked: {raw}");
        assert!(!raw.contains("\"last_message\""), "legacy field present: {raw}");
        assert!(raw.contains(&sha256_hex(secret_msg.as_bytes())), "{raw}");

        let loaded = PipeState::load(&state_path, "127.0.0.1:4403", 60, "/tmp/alerts.jsonl");
        assert_eq!(loaded.forwarded, 1);
        assert_eq!(loaded.dropped, 1);
        assert_eq!(loaded.last_message_digest, sha256_hex(secret_msg.as_bytes()));
        let mut check_copy = loaded.clone();
        assert_eq!(
            check_copy.check(secret_key, 1_700_000_120, false),
            GateVerdict::DuplicateCooldown(180)
        );

        let victim = base.join("victim.txt");
        fs::write(&victim, b"untouched").unwrap();
        let link_path = base.join("symlink-state.json");
        symlink(&victim, &link_path).unwrap();
        let err = loaded.try_save(&link_path).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");

        let _ = fs::remove_dir_all(&base);
    }
}
