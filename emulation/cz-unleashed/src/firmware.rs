// SPDX-License-Identifier: MIT
// Pure-Rust Unleashed Extra (f7-update-unlshd-*e.tgz) GitHub Release downloader,
// SHA-256 verifier, DfuSe STM32WB55 flash programmer (preserving /int LittleFS),
// HSDS heatshrink LZSS decoder, and buffered FAT32 sd.img formatter / non-destructive upgrader.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

pub const FLASH_BASE: u32 = 0x0800_0000;
pub const FLASH_SIZE: usize = 1 << 20; // 1 MiB
pub const SECURE_START: u32 = 0x080D_7000; // SFSA 0xD7: CPU2 area, never touched
pub const SD_SIZE: u64 = 256 << 20; // 256 MiB power-of-two FAT32

const GITHUB_LATEST_API: &str =
    "https://api.github.com/repos/DarkFlippers/unleashed-firmware/releases/latest";

#[derive(Clone, Debug)]
pub struct ReleaseAsset {
    pub tag_name: String,
    pub version_short: String, // e.g. "097e"
    pub version_label: String, // e.g. "unlshd-097e"
    pub asset_name: String,    // e.g. "flipper-z-f7-update-unlshd-097e.tgz"
    pub download_url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub struct InstallProgress {
    pub title: String,
    pub detail: String,
    pub percent: u8, // 0..=100
}

pub fn read_installed_version(profile_dir: &Path) -> Option<String> {
    if let Ok(v) = fs::read_to_string(profile_dir.join("firmware.version")) {
        let tr = v.trim();
        if !tr.is_empty() {
            return Some(tr.to_string());
        }
    }
    // Fallback: detect from uart.log if migrating from an older 0.1..0.5 profile
    for log_name in ["uart.log", "uart.log.prev"] {
        if let Ok(txt) = fs::read_to_string(profile_dir.join(log_name)) {
            if let Some(idx) = txt.find("unlshd-") {
                let tail = &txt[idx..];
                let end = tail
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                    .unwrap_or(tail.len());
                if end > 7 {
                    return Some(tail[..end].to_string());
                }
            }
        }
    }
    if profile_dir.join("flash.img").is_file() && profile_dir.join("sd.img").is_file() {
        return Some("unlshd-096e".to_string());
    }
    None
}

pub fn short_version_badge(ver: &str) -> String {
    let tr = ver.trim();
    if let Some(rest) = tr.strip_prefix("unlshd-") {
        rest.to_string()
    } else {
        tr.to_string()
    }
}

pub fn profile_has_images(profile_dir: &Path) -> bool {
    let fl = profile_dir.join("flash.img");
    let sd = profile_dir.join("sd.img");
    let fl_ok = fs::symlink_metadata(&fl)
        .map(|m| m.is_file() && !m.file_type().is_symlink() && m.len() == FLASH_SIZE as u64)
        .unwrap_or(false);
    let sd_ok = fs::symlink_metadata(&sd)
        .map(|m| {
            m.is_file()
                && !m.file_type().is_symlink()
                && m.len() >= (64 << 20)
                && m.len().is_power_of_two()
        })
        .unwrap_or(false);
    fl_ok && sd_ok
}

pub fn parse_github_extra_release(json_text: &str) -> Result<ReleaseAsset, String> {
    let v: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| format!("Invalid GitHub JSON: {e}"))?;
    let tag_name = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or("latest")
        .to_string();
    let assets = v
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| "GitHub release JSON has no assets array".to_string())?;

    // Specifically select the Extra ('e') F7 update package: flipper-z-f7-update-unlshd-*e.tgz
    let chosen = assets
        .iter()
        .find(|a| {
            let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
            name.starts_with("flipper-z-f7-update-") && name.ends_with("e.tgz")
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
                name.starts_with("flipper-z-f7-update-") && name.ends_with(".tgz")
            })
        })
        .ok_or_else(|| "No flipper-z-f7-update-*e.tgz asset found in release".to_string())?;

    let asset_name = chosen
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();
    let download_url = chosen
        .get("browser_download_url")
        .and_then(|u| u.as_str())
        .ok_or_else(|| "Missing browser_download_url".to_string())?
        .to_string();
    let size = chosen.get("size").and_then(|s| s.as_u64()).unwrap_or(0);
    let sha256 = chosen
        .get("digest")
        .and_then(|d| d.as_str())
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(|s| s.to_ascii_lowercase());

    // e.g. "flipper-z-f7-update-unlshd-097e.tgz" -> "unlshd-097e" / "097e"
    let stem = asset_name
        .strip_prefix("flipper-z-f7-update-")
        .unwrap_or(&asset_name)
        .trim_end_matches(".tgz");
    let version_label = stem.to_string();
    let version_short = short_version_badge(&version_label);

    Ok(ReleaseAsset {
        tag_name,
        version_short,
        version_label,
        asset_name,
        download_url,
        size,
        sha256,
    })
}

pub fn check_latest_extra_release() -> Result<ReleaseAsset, String> {
    let api_url = env::var("CZ_UNLEASHED_RELEASE_API")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| GITHUB_LATEST_API.to_string());

    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: cz-unleashed/0.6.0",
            &api_url,
        ])
        .output()
        .map_err(|e| format!("Failed to invoke curl: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "GitHub API request failed: {}",
            err.lines().next().unwrap_or("network error")
        ));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    parse_github_extra_release(&body)
}

fn verify_file_sha256(path: &Path, expected_size: u64, expected_sha256: Option<&str>) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if expected_size > 0 && meta.len() != expected_size {
        return None;
    }
    if meta.len() == 0 {
        return None;
    }
    let mut f = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let got = crate::ble::hex_encode(&hasher.finalize());
    if let Some(exp) = expected_sha256 {
        if got != exp {
            return None;
        }
    }
    Some(got)
}

pub fn download_release_asset<F>(
    asset: &ReleaseAsset,
    dest_tgz: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(InstallProgress),
{
    // Reuse an already-downloaded verified archive if present (e.g. cached .download.tgz.part)
    if let Some(got_hash) = verify_file_sha256(dest_tgz, asset.size, asset.sha256.as_deref()) {
        on_progress(InstallProgress {
            title: format!("Verified cached {} SHA-256", asset.version_label),
            detail: format!("sha256:{}...", &got_hash[..16]),
            percent: 58,
        });
        return Ok(());
    }

    let mut cmd = Command::new("curl");
    cmd.args([
        "-fSL",
        "--connect-timeout",
        "15",
        "--max-time",
        "600",
        "--retry",
        "3",
        "--retry-delay",
        "2",
        "-H",
        "User-Agent: cz-unleashed/0.6.1",
        &asset.download_url,
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Detach curl into its own session (with PR_SET_PDEATHSIG=SIGKILL) so czctl's
    // 120-second LCD idle SIGSTOP never freezes an active multi-MB download!
    unsafe {
        use std::os::unix::process::CommandExt;
        let parent = libc::getpid();
        cmd.pre_exec(move || {
            let _ = libc::setsid();
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 || libc::getppid() != parent
            {
                return Err(io::Error::other("parent exited"));
            }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start curl: {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to open curl stdout".to_string())?;

    let mut out_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(dest_tgz)
        .map_err(|e| format!("Cannot create {}: {e}", dest_tgz.display()))?;

    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    let mut last_pct: i32 = -1;

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(dest_tgz);
            return Err("Download cancelled".to_string());
        }
        let n = stdout
            .read(&mut buf)
            .map_err(|e| format!("Network read error: {e}"))?;
        if n == 0 {
            break;
        }
        out_file
            .write_all(&buf[..n])
            .map_err(|e| format!("Disk write error: {e}"))?;
        hasher.update(&buf[..n]);
        downloaded += n as u64;

        let pct = if asset.size > 0 {
            ((downloaded * 55) / asset.size).min(55) as u8
        } else {
            25
        };
        if (pct as i32) != last_pct {
            last_pct = pct as i32;
            let mb_done = (downloaded as f64) / (1024.0 * 1024.0);
            let detail = if asset.size > 0 {
                let mb_tot = (asset.size as f64) / (1024.0 * 1024.0);
                format!("{mb_done:.1} / {mb_tot:.1} MiB  ({})", asset.asset_name)
            } else {
                format!("{mb_done:.1} MiB  ({})", asset.asset_name)
            };
            on_progress(InstallProgress {
                title: format!("Downloading {} from GitHub...", asset.version_label),
                detail,
                percent: pct,
            });
        }
    }

    out_file
        .sync_all()
        .map_err(|e| format!("fsync download: {e}"))?;
    let status = child
        .wait()
        .map_err(|e| format!("curl process error: {e}"))?;
    if !status.success() {
        let _ = fs::remove_file(dest_tgz);
        return Err(format!("Download failed (curl exit {})", status));
    }

    if asset.size > 0 && downloaded != asset.size {
        let _ = fs::remove_file(dest_tgz);
        return Err(format!(
            "Incomplete download: got {downloaded} B, expected {} B",
            asset.size
        ));
    }

    let got_hash = crate::ble::hex_encode(&hasher.finalize());
    if let Some(expected) = &asset.sha256 {
        if &got_hash != expected {
            let _ = fs::remove_file(dest_tgz);
            return Err(format!(
                "SHA-256 mismatch: got {}, expected {}",
                &got_hash[..12],
                &expected[..12]
            ));
        }
    }
    on_progress(InstallProgress {
        title: format!("Verified {} SHA-256", asset.version_label),
        detail: format!("sha256:{}...", &got_hash[..16]),
        percent: 58,
    });
    Ok(())
}

/// Parse an ST DfuSe `.dfu` image into `(address, bytes)` segments.
pub fn parse_dfu(data: &[u8]) -> Result<Vec<(u32, Vec<u8>)>, String> {
    if data.len() < 11 || &data[0..5] != b"DfuSe" {
        return Err("Not a DfuSe firmware.dfu image".to_string());
    }
    let num_targets = data[10] as usize;
    let mut off = 11usize;
    let mut out = Vec::new();
    for _ in 0..num_targets {
        if off + 274 > data.len() || &data[off..off + 6] != b"Target" {
            return Err("Malformed DfuSe Target header".to_string());
        }
        let nel = u32::from_le_bytes(data[off + 270..off + 274].try_into().unwrap()) as usize;
        off += 274;
        for _ in 0..nel {
            if off + 8 > data.len() {
                return Err("Truncated DfuSe element header".to_string());
            }
            let addr = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
            let size = u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as usize;
            off += 8;
            if off + size > data.len() {
                return Err("Truncated DfuSe element payload".to_string());
            }
            out.push((addr, data[off..off + size].to_vec()));
            off += size;
        }
    }
    if out.is_empty() {
        return Err("DfuSe file contains zero flash elements".to_string());
    }
    Ok(out)
}

/// Program `firmware.dfu` elements into a 1 MiB STM32WB55 flash image, erasing ONLY
/// the touched 4 KiB sectors below `SECURE_START` (`0x080D7000`) so `/int` LittleFS
/// (`/int/.bt.keys` BLE bonds and device settings) survives every firmware upgrade!
pub fn program_flash_image(existing: Option<&[u8]>, dfu_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let elements = parse_dfu(dfu_bytes)?;
    let mut img = vec![0xFFu8; FLASH_SIZE];
    if let Some(prev) = existing {
        let copy_len = prev.len().min(FLASH_SIZE);
        img[..copy_len].copy_from_slice(&prev[..copy_len]);
    }
    for (addr, seg) in &elements {
        if seg.is_empty() {
            continue;
        }
        let end_addr = addr
            .checked_add(seg.len() as u32)
            .ok_or_else(|| "DfuSe address overflow".to_string())?;
        if *addr < FLASH_BASE || end_addr > SECURE_START {
            return Err(format!(
                "DfuSe segment {addr:#x}+{} outside user flash",
                seg.len()
            ));
        }
        let off = (*addr - FLASH_BASE) as usize;
        let first_page = off / 4096;
        let last_page = (off + seg.len() - 1) / 4096;
        img[first_page * 4096..(last_page + 1) * 4096].fill(0xFF);
    }
    for (addr, seg) in &elements {
        if seg.is_empty() {
            continue;
        }
        let off = (*addr - FLASH_BASE) as usize;
        img[off..off + seg.len()].copy_from_slice(seg);
    }
    Ok(img)
}

/// Pure-Rust decoder for Flipper's `HSDS` heatshrink (LZSS) compressed tar stream (`resources.ths`).
pub fn decode_ths_heatshrink(blob: &[u8]) -> Result<Vec<u8>, String> {
    if blob.len() < 7 || &blob[0..4] != b"HSDS" {
        return Err("Invalid resources.ths: missing HSDS header".to_string());
    }
    let window_sz2 = blob[5] as u32;
    let lookahead_sz2 = blob[6] as u32;
    if !(4..=15).contains(&window_sz2) || !(3..window_sz2).contains(&lookahead_sz2) {
        return Err(format!(
            "Invalid HSDS parameters (window={window_sz2}, lookahead={lookahead_sz2})"
        ));
    }

    let data = &blob[7..];
    let mut out = Vec::with_capacity(blob.len() * 2);
    let mut acc: u64 = 0;
    let mut nbits: u32 = 0;
    let mut pos: usize = 0;

    let next_bits = |k: u32, acc: &mut u64, nbits: &mut u32, pos: &mut usize| -> Option<u32> {
        while *nbits < k {
            if *pos >= data.len() {
                return None;
            }
            *acc = (*acc << 8) | (data[*pos] as u64);
            *pos += 1;
            *nbits += 8;
        }
        *nbits -= k;
        let mask = (1u64 << k) - 1;
        let v = ((*acc >> *nbits) & mask) as u32;
        *acc &= (1u64 << *nbits) - 1;
        Some(v)
    };

    while let Some(tag) = next_bits(1, &mut acc, &mut nbits, &mut pos) {
        if tag == 1 {
            let Some(b) = next_bits(8, &mut acc, &mut nbits, &mut pos) else {
                break;
            };
            out.push(b as u8);
        } else {
            let Some(idx) = next_bits(window_sz2, &mut acc, &mut nbits, &mut pos) else {
                break;
            };
            let Some(cnt) = next_bits(lookahead_sz2, &mut acc, &mut nbits, &mut pos) else {
                break;
            };
            let off = (idx as usize) + 1;
            let count = (cnt as usize) + 1;
            for _ in 0..count {
                let b = if off <= out.len() {
                    out[out.len() - off]
                } else {
                    0
                };
                out.push(b);
            }
        }
    }
    Ok(out)
}

/// 64-slot x 64 KiB (4 MiB) write-back block cache over a disk image `File`.
/// Accelerates `fatfs` FAT table + directory entry updates over ~1,800 files by ~100x
/// while keeping untouched zero-filled sparse blocks unallocated on disk.
struct BlockCachedFile {
    file: File,
    len: u64,
    pos: u64,
    blocks: HashMap<u64, (u64, bool, Box<[u8; Self::BLK]>)>, // blk_idx -> (lru_tick, dirty, data)
    written_on_disk: HashSet<u64>,
    tick: u64,
    fresh_sparse: bool,
}

impl BlockCachedFile {
    const BLK: usize = 64 * 1024;
    const MAX_SLOTS: usize = 64; // 4 MiB cache cap

    fn new(mut file: File, len: u64, fresh_sparse: bool) -> io::Result<Self> {
        file.seek(SeekFrom::Start(0))?;
        Ok(Self {
            file,
            len,
            pos: 0,
            blocks: HashMap::with_capacity(Self::MAX_SLOTS),
            written_on_disk: HashSet::new(),
            tick: 0,
            fresh_sparse,
        })
    }

    fn flush_slot(&mut self, blk_idx: u64, data: &[u8; Self::BLK]) -> io::Result<()> {
        let offset = blk_idx * (Self::BLK as u64);
        if offset >= self.len {
            return Ok(());
        }
        let valid = ((self.len - offset) as usize).min(Self::BLK);
        if self.fresh_sparse
            && !self.written_on_disk.contains(&blk_idx)
            && data[..valid].iter().all(|&b| b == 0)
        {
            return Ok(());
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(&data[..valid])?;
        self.written_on_disk.insert(blk_idx);
        Ok(())
    }

    fn ensure_block(&mut self, blk_idx: u64) -> io::Result<&mut (u64, bool, Box<[u8; Self::BLK]>)> {
        self.tick += 1;
        if !self.blocks.contains_key(&blk_idx) {
            if self.blocks.len() >= Self::MAX_SLOTS {
                let victim = *self
                    .blocks
                    .iter()
                    .min_by_key(|(_, (t, _, _))| *t)
                    .unwrap()
                    .0;
                if let Some((_, dirty, data)) = self.blocks.remove(&victim) {
                    if dirty {
                        self.flush_slot(victim, &data)?;
                    }
                }
            }
            let mut buf = Box::new([0u8; Self::BLK]);
            let offset = blk_idx * (Self::BLK as u64);
            let must_read = !self.fresh_sparse || self.written_on_disk.contains(&blk_idx);
            if must_read && offset < self.len {
                self.file.seek(SeekFrom::Start(offset))?;
                let valid = ((self.len - offset) as usize).min(Self::BLK);
                let mut got = 0;
                while got < valid {
                    let n = self.file.read(&mut buf[got..valid])?;
                    if n == 0 {
                        break;
                    }
                    got += n;
                }
            }
            self.blocks.insert(blk_idx, (self.tick, false, buf));
        }
        let slot = self.blocks.get_mut(&blk_idx).unwrap();
        slot.0 = self.tick;
        Ok(slot)
    }

    fn flush_all_and_sync(&mut self) -> io::Result<()> {
        let mut dirty_keys: Vec<u64> = self
            .blocks
            .iter()
            .filter_map(|(&k, (_, d, _))| if *d { Some(k) } else { None })
            .collect();
        dirty_keys.sort_unstable();
        for k in dirty_keys {
            let data = self.blocks.get(&k).unwrap().2.clone();
            self.flush_slot(k, &data)?;
            self.blocks.get_mut(&k).unwrap().1 = false;
        }
        self.file.flush()?;
        self.file.sync_all()
    }
}

impl Read for BlockCachedFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let total = ((self.len - self.pos) as usize).min(out.len());
        let mut done = 0usize;
        while done < total {
            let blk_idx = self.pos / (Self::BLK as u64);
            let blk_off = (self.pos % (Self::BLK as u64)) as usize;
            let n = (total - done).min(Self::BLK - blk_off);
            let slot = self.ensure_block(blk_idx)?;
            out[done..done + n].copy_from_slice(&slot.2[blk_off..blk_off + n]);
            self.pos += n as u64;
            done += n;
        }
        Ok(total)
    }
}

impl Write for BlockCachedFile {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        if self.pos >= self.len || src.is_empty() {
            return Ok(0);
        }
        let total = ((self.len - self.pos) as usize).min(src.len());
        let mut done = 0usize;
        while done < total {
            let blk_idx = self.pos / (Self::BLK as u64);
            let blk_off = (self.pos % (Self::BLK as u64)) as usize;
            let n = (total - done).min(Self::BLK - blk_off);
            let slot = self.ensure_block(blk_idx)?;
            slot.2[blk_off..blk_off + n].copy_from_slice(&src[done..done + n]);
            slot.1 = true;
            self.pos += n as u64;
            done += n;
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for BlockCachedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next: i64 = match pos {
            SeekFrom::Start(o) => o as i64,
            SeekFrom::End(d) => (self.len as i64) + d,
            SeekFrom::Current(d) => (self.pos as i64) + d,
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "negative seek",
            ));
        }
        self.pos = (next as u64).min(self.len);
        Ok(self.pos)
    }
}

fn fat_write_file<T: fatfs::ReadWriteSeek>(
    fs: &FileSystem<T>,
    rel_path: &str,
    content: &[u8],
) -> io::Result<()> {
    let clean = rel_path.trim_matches('/');
    if clean.is_empty() {
        return Ok(());
    }
    let parts: Vec<&str> = clean
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return Ok(());
    }
    let mut dir = fs.root_dir();
    for &comp in &parts[..parts.len() - 1] {
        dir = dir.create_dir(comp)?;
    }
    let leaf = parts[parts.len() - 1];
    let mut f = dir.create_file(leaf)?;
    f.truncate()?;
    f.write_all(content)?;
    f.flush()?;
    Ok(())
}

fn fat_mkdir_all<T: fatfs::ReadWriteSeek>(fs: &FileSystem<T>, rel_path: &str) -> io::Result<()> {
    let clean = rel_path.trim_matches('/');
    let mut dir = fs.root_dir();
    for comp in clean.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if comp == ".." {
            return Ok(());
        }
        dir = dir.create_dir(comp)?;
    }
    Ok(())
}

/// Remove installed Unleashed firmware, virtual STM32WB55 flash/NVRAM/enclave, and SD card
/// images from `profile_dir` (preserving the user's `lcd.theme` UI preference), returning
/// the total bytes freed on disk.
pub fn uninstall_firmware(profile_dir: &Path) -> Result<u64, String> {
    if !profile_dir.exists() {
        return Ok(0);
    }
    let mut freed = 0u64;
    for name in [
        "flash.img",
        "flash.img.new",
        "sd.img",
        "sd.img.new",
        "firmware.version",
        "firmware.version.tmp",
        "nvram.bin",
        "radio.state",
        "enclave.keys",
        ".download.tgz.part",
        "uart.log",
        "uart.log.prev",
        "engine.log",
        "engine.log.prev",
        "display.ready",
        "usb.want",
        "ble.status",
    ] {
        let p = profile_dir.join(name);
        if let Ok(meta) = fs::symlink_metadata(&p) {
            let sz = meta.len();
            fs::remove_file(&p).map_err(|e| format!("remove {}: {e}", p.display()))?;
            freed += sz;
        }
    }
    let ir_dir = profile_dir.join("ir-tx");
    if ir_dir.is_dir() {
        let _ = fs::remove_dir_all(&ir_dir);
    }
    Ok(freed)
}

/// Install or upgrade `profile_dir` (`flash.img` + `sd.img` + `firmware.version`)
/// from a local Unleashed `.tgz` update package, preserving `/int` BLE bonds & settings
/// and all user SD card files. Returns the installed firmware version label.
pub fn install_update_tgz<F>(
    tgz_path: &Path,
    profile_dir: &Path,
    on_progress: F,
) -> Result<String, String>
where
    F: FnMut(InstallProgress),
{
    install_update_tgz_opts(tgz_path, profile_dir, false, on_progress)
}

/// Install, non-destructively repair/upgrade (`clean_wipe = false`), or clean factory-reset
/// (`clean_wipe = true`) `profile_dir` from a local Unleashed `.tgz` update package.
pub fn install_update_tgz_opts<F>(
    tgz_path: &Path,
    profile_dir: &Path,
    clean_wipe: bool,
    mut on_progress: F,
) -> Result<String, String>
where
    F: FnMut(InstallProgress),
{
    fs::create_dir_all(profile_dir)
        .map_err(|e| format!("mkdir {}: {e}", profile_dir.display()))?;

    on_progress(InstallProgress {
        title: "Unpacking Unleashed update package...".to_string(),
        detail: tgz_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        percent: 60,
    });

    let tgz_file =
        File::open(tgz_path).map_err(|e| format!("Cannot open {}: {e}", tgz_path.display()))?;
    let gz = GzDecoder::new(tgz_file);
    let mut outer = tar::Archive::new(gz);

    let mut dfu_bytes: Option<Vec<u8>> = None;
    let mut fuf_text: Option<String> = None;
    let mut resources_tar_bytes: Option<Vec<u8>> = None;
    let mut folder_label = String::new();

    let entries = outer
        .entries()
        .map_err(|e| format!("Not a valid .tgz archive: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Corrupt tar entry: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path_str = entry
            .path()
            .map_err(|e| format!("Invalid path in tar: {e}"))?
            .to_string_lossy()
            .into_owned();
        let file_name = path_str.rsplit('/').next().unwrap_or(&path_str);
        if file_name == "update.fuf" {
            if let Some(parent) = path_str.rsplit('/').nth(1) {
                folder_label = parent.trim_start_matches("f7-update-").to_string();
            }
            let mut s = String::new();
            entry
                .read_to_string(&mut s)
                .map_err(|e| format!("read update.fuf: {e}"))?;
            fuf_text = Some(s);
        } else if file_name == "firmware.dfu" {
            let mut b = Vec::new();
            entry
                .read_to_end(&mut b)
                .map_err(|e| format!("read firmware.dfu: {e}"))?;
            dfu_bytes = Some(b);
        } else if file_name == "resources.ths" {
            on_progress(InstallProgress {
                title: "Decompressing Extra apps & SD assets...".to_string(),
                detail: "Decoding HSDS heatshrink stream...".to_string(),
                percent: 65,
            });
            let mut ths = Vec::new();
            entry
                .read_to_end(&mut ths)
                .map_err(|e| format!("read resources.ths: {e}"))?;
            resources_tar_bytes = Some(decode_ths_heatshrink(&ths)?);
        } else if file_name == "resources.tar" {
            let mut b = Vec::new();
            entry
                .read_to_end(&mut b)
                .map_err(|e| format!("read resources.tar: {e}"))?;
            resources_tar_bytes = Some(b);
        } else if file_name == "resources.tar.gz" {
            let mut dec = GzDecoder::new(entry);
            let mut b = Vec::new();
            dec.read_to_end(&mut b)
                .map_err(|e| format!("read resources.tar.gz: {e}"))?;
            resources_tar_bytes = Some(b);
        }
    }

    let Some(dfu) = dfu_bytes else {
        return Err("Update package contains no firmware.dfu".to_string());
    };
    let mut version_label = if !folder_label.is_empty() {
        folder_label
    } else {
        "unlshd-custom".to_string()
    };
    if let Some(fuf) = &fuf_text {
        for line in fuf.lines() {
            if let Some(target) = line.strip_prefix("Target:") {
                if target.trim() != "7" {
                    return Err(format!(
                        "Incompatible hardware target {} (expected F7)",
                        target.trim()
                    ));
                }
            }
            if let Some(info) = line.strip_prefix("Info:") {
                let first_tok = info.split_whitespace().next().unwrap_or("").trim();
                if first_tok.starts_with("unlshd-") && version_label == "unlshd-custom" {
                    version_label = first_tok.to_string();
                }
            }
        }
    }

    // 1. Program flash.img (preserving /int LittleFS pages unless clean_wipe == true)
    on_progress(InstallProgress {
        title: format!("Flashing {} to STM32WB55...", version_label),
        detail: if clean_wipe {
            "Clean factory erase of STM32WB55 flash".to_string()
        } else {
            "Preserving /int LittleFS & BLE bonds".to_string()
        },
        percent: 72,
    });
    let flash_path = profile_dir.join("flash.img");
    let existing_flash = if clean_wipe {
        None
    } else {
        fs::read(&flash_path).ok()
    };
    let new_flash = program_flash_image(existing_flash.as_deref(), &dfu)?;
    let flash_tmp = profile_dir.join("flash.img.new");
    {
        let mut ff = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&flash_tmp)
            .map_err(|e| format!("write flash.img.new: {e}"))?;
        ff.write_all(&new_flash)
            .map_err(|e| format!("write flash.img.new: {e}"))?;
        ff.sync_all()
            .map_err(|e| format!("fsync flash.img.new: {e}"))?;
    }

    // 2. Populate or non-destructively upgrade sd.img (FAT32)
    let sd_path = profile_dir.join("sd.img");
    if clean_wipe {
        for stale in ["sd.img", "sd.img.new", "nvram.bin", "radio.state", "enclave.keys"] {
            let _ = fs::remove_file(profile_dir.join(stale));
        }
    }
    let upgrading_existing_sd = !clean_wipe
        && fs::symlink_metadata(&sd_path)
            .map(|m| m.is_file() && !m.file_type().is_symlink() && m.len() >= (64 << 20))
            .unwrap_or(false);

    let sd_work_path = if upgrading_existing_sd {
        sd_path.clone()
    } else {
        profile_dir.join("sd.img.new")
    };

    let sd_len = if upgrading_existing_sd {
        fs::metadata(&sd_work_path).map(|m| m.len()).unwrap_or(SD_SIZE)
    } else {
        let f = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&sd_work_path)
            .map_err(|e| format!("create sd.img.new: {e}"))?;
        f.set_len(SD_SIZE)
            .map_err(|e| format!("truncate sd.img.new: {e}"))?;
        drop(f);
        SD_SIZE
    };

    let raw_sd_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&sd_work_path)
        .map_err(|e| format!("open {}: {e}", sd_work_path.display()))?;

    let mut cached = BlockCachedFile::new(raw_sd_file, sd_len, !upgrading_existing_sd)
        .map_err(|e| format!("init SD cache: {e}"))?;

    if !upgrading_existing_sd {
        on_progress(InstallProgress {
            title: "Formatting 256 MiB FAT32 SD card...".to_string(),
            detail: "Volume label: FLIPPER".to_string(),
            percent: 75,
        });
        let fmt_opts = FormatVolumeOptions::new()
            .fat_type(FatType::Fat32)
            .bytes_per_cluster(4096)
            .volume_label(*b"FLIPPER    ");
        fatfs::format_volume(&mut cached, fmt_opts)
            .map_err(|e| format!("FAT32 format failed: {e}"))?;
    }

    {
        let fs_fat = FileSystem::new(&mut cached, FsOptions::new())
            .map_err(|e| format!("Mount FAT32 sd.img failed: {e}"))?;

        if let Some(res_tar) = &resources_tar_bytes {
            // Count entries first for accurate progress bar
            let total_files = tar::Archive::new(Cursor::new(res_tar.as_slice()))
                .entries()
                .map(|it| it.count())
                .unwrap_or(1000)
                .max(1);

            let mut inner = tar::Archive::new(Cursor::new(res_tar.as_slice()));
            let mut idx = 0usize;
            let mut last_p = 76u8;
            for ent_res in inner
                .entries()
                .map_err(|e| format!("resources tar: {e}"))?
            {
                let mut ent = ent_res.map_err(|e| format!("resources entry: {e}"))?;
                idx += 1;
                let rel = ent
                    .path()
                    .map_err(|e| format!("resources path: {e}"))?
                    .to_string_lossy()
                    .into_owned();
                let rel_clean = rel
                    .trim_start_matches("./")
                    .trim_start_matches("resources/")
                    .trim_matches('/');
                if rel_clean.is_empty() {
                    continue;
                }
                if ent.header().entry_type().is_dir() {
                    fat_mkdir_all(&fs_fat, rel_clean)
                        .map_err(|e| format!("SD mkdir {rel_clean}: {e}"))?;
                } else if ent.header().entry_type().is_file() {
                    let mut buf = Vec::with_capacity(ent.header().size().unwrap_or(0) as usize);
                    ent.read_to_end(&mut buf)
                        .map_err(|e| format!("read {rel_clean}: {e}"))?;
                    fat_write_file(&fs_fat, rel_clean, &buf)
                        .map_err(|e| format!("SD write {rel_clean}: {e}"))?;
                }
                let p = 76 + (((idx * 21) / total_files).min(21) as u8);
                if p != last_p {
                    last_p = p;
                    on_progress(InstallProgress {
                        title: if upgrading_existing_sd {
                            format!("Updating SD apps & resources ({version_label})...")
                        } else {
                            format!("Writing Extra apps & assets to SD ({version_label})...")
                        },
                        detail: format!("{idx} / {total_files} items  (user files preserved)"),
                        percent: p,
                    });
                }
            }
        }

        fs_fat
            .unmount()
            .map_err(|e| format!("FAT32 unmount failed: {e}"))?;
    }

    on_progress(InstallProgress {
        title: "Syncing storage images...".to_string(),
        detail: version_label.clone(),
        percent: 99,
    });
    cached
        .flush_all_and_sync()
        .map_err(|e| format!("SD fsync failed: {e}"))?;
    drop(cached);

    fs::rename(&flash_tmp, &flash_path).map_err(|e| format!("publish flash.img: {e}"))?;
    if !upgrading_existing_sd {
        fs::rename(&sd_work_path, &sd_path).map_err(|e| format!("publish sd.img: {e}"))?;
    }
    let ver_tmp = profile_dir.join("firmware.version.tmp");
    fs::write(&ver_tmp, format!("{version_label}\n"))
        .map_err(|e| format!("write firmware.version: {e}"))?;
    fs::rename(&ver_tmp, profile_dir.join("firmware.version"))
        .map_err(|e| format!("publish firmware.version: {e}"))?;

    on_progress(InstallProgress {
        title: format!("Installed {version_label}"),
        detail: "Starting virtual STM32WB55...".to_string(),
        percent: 100,
    });
    Ok(version_label)
}
