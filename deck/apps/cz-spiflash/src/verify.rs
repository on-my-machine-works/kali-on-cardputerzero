//! Dual-read SHA-256 verification for SPI flash dumps.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

/// Result of hashing two sequential flash reads (`read1.bin` and `read2.bin`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DualReadReport {
    pub read1_path: PathBuf,
    pub read2_path: PathBuf,
    pub read1_sha256: String,
    pub read2_sha256: String,
    pub read1_bytes: u64,
    pub read2_bytes: u64,
    pub matched: bool,
}

impl DualReadReport {
    /// Path to the verified dump when `matched` is true.
    pub fn verified_path(&self) -> Option<&Path> {
        if self.matched { Some(&self.read1_path) } else { None }
    }

    /// Verdict label for the UI.
    pub fn verdict(&self) -> &'static str {
        if self.matched {
            "MATCH (VERIFIED)"
        } else {
            "MISMATCH — CHECK CLIP"
        }
    }
}

/// Compute lowercase hex SHA-256 and byte length of `path`.
pub fn sha256_file(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}

/// Hash both dump files and compare sizes and SHA-256 digests.
pub fn verify_dual_read(read1: &Path, read2: &Path) -> io::Result<DualReadReport> {
    let (h1, s1) = sha256_file(read1)?;
    let (h2, s2) = sha256_file(read2)?;
    let matched = s1 == s2 && h1 == h2 && s1 > 0;
    Ok(DualReadReport {
        read1_path: read1.to_path_buf(),
        read2_path: read2.to_path_buf(),
        read1_sha256: h1,
        read2_sha256: h2,
        read1_bytes: s1,
        read2_bytes: s2,
        matched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cz-spiflash-verify-{}-{name}", std::process::id()))
    }

    #[test]
    fn matching_files_verify_ok() {
        let p1 = temp_path("match1.bin");
        let p2 = temp_path("match2.bin");
        let data = b"Winbond W25Q128.V test dump payload 0123456789";
        std::fs::write(&p1, data).unwrap();
        std::fs::write(&p2, data).unwrap();

        let report = verify_dual_read(&p1, &p2).unwrap();
        assert!(report.matched);
        assert_eq!(report.read1_sha256, report.read2_sha256);
        assert_eq!(report.read1_sha256.len(), 64);
        assert_eq!(report.read1_bytes, data.len() as u64);
        assert_eq!(report.verdict(), "MATCH (VERIFIED)");
        assert_eq!(report.verified_path(), Some(p1.as_path()));

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn mismatched_files_fail_verification() {
        let p1 = temp_path("diff1.bin");
        let p2 = temp_path("diff2.bin");
        std::fs::write(&p1, b"AAAA_read_one_content").unwrap();
        std::fs::write(&p2, b"BBBB_bitflip_content!").unwrap();

        let report = verify_dual_read(&p1, &p2).unwrap();
        assert!(!report.matched);
        assert_ne!(report.read1_sha256, report.read2_sha256);
        assert_eq!(report.verdict(), "MISMATCH — CHECK CLIP");
        assert!(report.verified_path().is_none());

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn empty_files_do_not_verify() {
        let p1 = temp_path("empty1.bin");
        let p2 = temp_path("empty2.bin");
        std::fs::write(&p1, b"").unwrap();
        std::fs::write(&p2, b"").unwrap();

        let report = verify_dual_read(&p1, &p2).unwrap();
        assert!(!report.matched);
        assert!(report.verified_path().is_none());

        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }
}
