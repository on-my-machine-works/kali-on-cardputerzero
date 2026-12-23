//! QR Ferry: small files from `~/captures` as QR codes, for a phone to scan.
//!
//! A short text is one plain code. Anything else becomes a loop of `CZQR1` frames.

use std::fmt;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};

use super::session::{self, SessionError};

pub const MAX_FERRY_BYTES: usize = 4096;
/// The panel height, less a frame and a margin of 1 px each.
pub const QR_CANVAS_MAX: u32 = 166;
pub const QR_CANVAS_X: u32 = 2;
pub const QR_CANVAS_Y: u32 = 2;
pub const QUIET_MODULES: u32 = 4;

const MAX_WALK_DEPTH: usize = 8;
const MAX_BROWSE_ENTRIES: usize = 512;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Density {
    /// Up to version 7: (45 modules + 8 quiet) * 3 px = 159 px.
    Safe3px,
    /// Up to version 14: (73 modules + 8 quiet) * 2 px = 162 px.
    Dense2px,
}

impl Density {
    pub const fn min_module_px(self) -> u32 {
        match self {
            Self::Safe3px => 3,
            Self::Dense2px => 2,
        }
    }

    pub fn max_version(self) -> Version {
        match self {
            Self::Safe3px => Version::new(7),
            Self::Dense2px => Version::new(14),
        }
    }

    /// A multiple of 3, so Base64 needs no padding.
    pub const fn raw_chunk_bytes(self) -> usize {
        match self {
            Self::Safe3px => 72,
            Self::Dense2px => 240,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Safe3px => "Safe 3px",
            Self::Dense2px => "Dense 2px",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Safe3px => "3px",
            Self::Dense2px => "2px",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Safe3px => Self::Dense2px,
            Self::Dense2px => Self::Safe3px,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FrameMode {
    RawSingle,
    Chunked,
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum FerryError {
    Oversized(usize),
    EncodeFailed,
    EmptyFrames,
    MalformedFrame(String),
    DuplicateFrame(usize),
    MissingFrame(usize),
    MixedTransfer,
    InvalidBase64,
    ChecksumMismatch { expected: String, actual: String },
}

impl fmt::Display for FerryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversized(n) => write!(f, "file too large ({n} B > {MAX_FERRY_BYTES} B max)"),
            Self::EncodeFailed => f.write_str("QR encoding failed"),
            Self::EmptyFrames => f.write_str("no frames supplied"),
            Self::MalformedFrame(why) => write!(f, "malformed CZQR1 frame: {why}"),
            Self::DuplicateFrame(idx) => write!(f, "conflicting duplicate frame {idx}"),
            Self::MissingFrame(idx) => write!(f, "missing frame {idx}"),
            Self::MixedTransfer => f.write_str("frames belong to different transfers"),
            Self::InvalidBase64 => f.write_str("invalid Base64 chunk"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "CRC32 mismatch (expected {expected}, got {actual})")
            }
        }
    }
}

impl std::error::Error for FerryError {}

/// The same CRC-32 as `zlib.crc32`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn crc32_hex(data: &[u8]) -> String {
    format!("{:08x}", crc32(data))
}

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(B64_ENC[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_ENC[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_ENC[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_ENC[(n & 0x3F) as usize] as char);
        i += 3;
    }
    match data.len() - i {
        1 => {
            let n = (data[i] as u32) << 16;
            out.push(B64_ENC[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_ENC[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
            out.push(B64_ENC[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_ENC[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64_ENC[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[cfg_attr(not(test), allow(dead_code))]
fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn base64_decode(s: &str) -> Result<Vec<u8>, FerryError> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(FerryError::InvalidBase64);
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for (ci, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = (ci + 1) * 4 == bytes.len();
        let a = b64_val(chunk[0]).ok_or(FerryError::InvalidBase64)?;
        let b = b64_val(chunk[1]).ok_or(FerryError::InvalidBase64)?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err(FerryError::InvalidBase64);
            }
            out.push((a << 2) | (b >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(FerryError::InvalidBase64);
            }
            let c = b64_val(chunk[2]).ok_or(FerryError::InvalidBase64)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = b64_val(chunk[2]).ok_or(FerryError::InvalidBase64)?;
            let d = b64_val(chunk[3]).ok_or(FerryError::InvalidBase64)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

#[cfg_attr(not(test), allow(dead_code))]
pub struct EncodedFrame {
    pub payload: String,
    pub modules: usize,
    pub version: u8,
    pub module_px: u32,
    pub canvas_px: u32,
    pub inset_px: u32,
    pub code: QrCode,
}

pub struct TransferPlan {
    pub mode: FrameMode,
    pub crc32_hex: String,
    pub byte_len: usize,
    pub frames: Vec<EncodedFrame>,
}

fn encode_bounded(payload: &str, max_version: Version, min_module_px: u32) -> Option<EncodedFrame> {
    let segments = QrSegment::make_segments(payload);
    let code = [QrCodeEcc::Medium, QrCodeEcc::Low].into_iter().find_map(|ecc| {
        QrCode::encode_segments_advanced(&segments, ecc, Version::MIN, max_version, None, true).ok()
    })?;
    let modules = code.size() as u32;
    let module_px = QR_CANVAS_MAX / (modules + 2 * QUIET_MODULES);
    if module_px < min_module_px || module_px < 2 {
        return None;
    }
    let qr_span = modules * module_px;
    if qr_span + 2 * QUIET_MODULES * module_px > QR_CANVAS_MAX {
        return None;
    }
    let inset_px = (QR_CANVAS_MAX - qr_span) / 2;
    if inset_px < QUIET_MODULES * module_px {
        return None;
    }
    Some(EncodedFrame {
        payload: payload.to_string(),
        modules: modules as usize,
        version: code.version().value(),
        module_px,
        canvas_px: QR_CANVAS_MAX,
        inset_px,
        code,
    })
}

/// UTF-8 text that fits is one plain code, so any phone scanner can import it.
/// The rest is split into `CZQR1|<idx>/<total>|<crc32_hex>|<b64_chunk>` frames.
pub fn plan_transfer(data: &[u8], density: Density) -> Result<TransferPlan, FerryError> {
    if data.len() > MAX_FERRY_BYTES {
        return Err(FerryError::Oversized(data.len()));
    }
    let crc = crc32_hex(data);
    if !data.is_empty() {
        if let Ok(text) = std::str::from_utf8(data) {
            if let Some(frame) =
                encode_bounded(text, density.max_version(), density.min_module_px())
            {
                return Ok(TransferPlan {
                    mode: FrameMode::RawSingle,
                    crc32_hex: crc,
                    byte_len: data.len(),
                    frames: vec![frame],
                });
            }
        }
    }

    let chunk_size = density.raw_chunk_bytes();
    let chunks: Vec<&[u8]> =
        if data.is_empty() { vec![b""] } else { data.chunks(chunk_size).collect() };
    let total = chunks.len();
    let mut frames = Vec::with_capacity(total);
    for (i, chunk) in chunks.iter().enumerate() {
        let idx = i + 1;
        let payload = format!("CZQR1|{idx}/{total}|{crc}|{}", base64_encode(chunk));
        let frame = encode_bounded(&payload, density.max_version(), density.min_module_px())
            .ok_or(FerryError::EncodeFailed)?;
        frames.push(frame);
    }
    Ok(TransferPlan { mode: FrameMode::Chunked, crc32_hex: crc, byte_len: data.len(), frames })
}

/// The frames may be in any order.
#[cfg_attr(not(test), allow(dead_code))]
pub fn reassemble_frames(frames: &[&str]) -> Result<Vec<u8>, FerryError> {
    if frames.is_empty() {
        return Err(FerryError::EmptyFrames);
    }
    if frames.len() == 1 && !frames[0].starts_with("CZQR1|") {
        let raw = frames[0].as_bytes();
        if raw.len() > MAX_FERRY_BYTES {
            return Err(FerryError::Oversized(raw.len()));
        }
        return Ok(raw.to_vec());
    }

    let mut expected_total: Option<usize> = None;
    let mut expected_crc: Option<String> = None;
    let mut slots: Vec<Option<Vec<u8>>> = Vec::new();

    for &frame in frames {
        let rest = frame
            .strip_prefix("CZQR1|")
            .ok_or_else(|| FerryError::MalformedFrame("missing CZQR1 prefix".into()))?;
        let mut parts = rest.splitn(3, '|');
        let seq =
            parts.next().ok_or_else(|| FerryError::MalformedFrame("missing index/total".into()))?;
        let crc = parts.next().ok_or_else(|| FerryError::MalformedFrame("missing crc32".into()))?;
        let b64 =
            parts.next().ok_or_else(|| FerryError::MalformedFrame("missing payload".into()))?;
        if crc.len() != 8 || !crc.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FerryError::MalformedFrame("invalid crc32 hex".into()));
        }
        let (idx_s, total_s) = seq
            .split_once('/')
            .ok_or_else(|| FerryError::MalformedFrame("invalid idx/total".into()))?;
        let idx: usize =
            idx_s.parse().map_err(|_| FerryError::MalformedFrame("bad frame index".into()))?;
        let total: usize =
            total_s.parse().map_err(|_| FerryError::MalformedFrame("bad frame total".into()))?;
        if total == 0 || idx == 0 || idx > total || total > MAX_FERRY_BYTES {
            return Err(FerryError::MalformedFrame("frame index out of range".into()));
        }
        match expected_total {
            None => {
                expected_total = Some(total);
                slots.resize(total, None);
            }
            Some(prev) if prev != total => return Err(FerryError::MixedTransfer),
            Some(_) => {}
        }
        let crc_lower = crc.to_ascii_lowercase();
        match &expected_crc {
            None => expected_crc = Some(crc_lower),
            Some(prev) if *prev != crc_lower => return Err(FerryError::MixedTransfer),
            Some(_) => {}
        }
        let decoded = base64_decode(b64)?;
        if let Some(existing) = &slots[idx - 1] {
            if *existing != decoded {
                return Err(FerryError::DuplicateFrame(idx));
            }
        } else {
            slots[idx - 1] = Some(decoded);
        }
    }

    let mut out = Vec::new();
    for (i, slot) in slots.into_iter().enumerate() {
        let chunk = slot.ok_or(FerryError::MissingFrame(i + 1))?;
        if out.len() + chunk.len() > MAX_FERRY_BYTES {
            return Err(FerryError::Oversized(out.len() + chunk.len()));
        }
        out.extend_from_slice(&chunk);
    }
    let expected = expected_crc.unwrap_or_default();
    let actual = crc32_hex(&out);
    if actual != expected {
        return Err(FerryError::ChecksumMismatch { expected, actual });
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FerryFileEntry {
    pub path: PathBuf,
    pub rel_display: String,
    pub file_name: String,
    pub size: u64,
    pub oversized: bool,
    pub active_session_item: bool,
    pub is_note: bool,
    pub modified_unix: u64,
}

/// The active session's files first, then notes.
pub fn discover_captures_in(
    captures_root: &Path,
    hub_path: &Path,
    check_sys_vault: bool,
) -> Result<Vec<FerryFileEntry>, SessionError> {
    if check_sys_vault {
        cz_hub::vault::check().map_err(|e| {
            if session::is_vault_locked_io(&e) {
                SessionError::VaultLocked
            } else {
                SessionError::Io(e)
            }
        })?;
    }
    if !captures_root.exists() {
        return Ok(Vec::new());
    }
    let active = session::active_session_in(hub_path);
    let active_prefix = active.as_deref().map(|s| format!("sessions/{s}/"));
    let mut entries = Vec::new();
    let mut stack = vec![(captures_root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH || entries.len() >= MAX_BROWSE_ENTRIES {
            break;
        }
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if session::is_vault_locked_io(&e) => return Err(SessionError::VaultLocked),
            Err(_) => continue,
        };
        for item in rd.flatten() {
            if entries.len() >= MAX_BROWSE_ENTRIES {
                break;
            }
            let name = item.file_name();
            if name.as_bytes().starts_with(b".") {
                continue;
            }
            let path = item.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < MAX_WALK_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file() {
                let rel_display = path
                    .strip_prefix(captures_root)
                    .unwrap_or(&path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let file_name = name.to_string_lossy().into_owned();
                let size = meta.len();
                let oversized = size > MAX_FERRY_BYTES as u64;
                let active_session_item =
                    active_prefix.as_deref().is_some_and(|p| rel_display.starts_with(p));
                let is_note = rel_display.contains("/notes/") || rel_display.starts_with("notes/");
                let modified_unix = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                entries.push(FerryFileEntry {
                    path,
                    rel_display,
                    file_name,
                    size,
                    oversized,
                    active_session_item,
                    is_note,
                    modified_unix,
                });
            }
        }
    }

    let priority = |e: &FerryFileEntry| -> u8 {
        if e.oversized {
            if e.active_session_item {
                4
            } else {
                5
            }
        } else if e.active_session_item && e.is_note {
            0
        } else if e.active_session_item {
            1
        } else if e.is_note {
            2
        } else {
            3
        }
    };
    entries.sort_by(|a, b| {
        priority(a)
            .cmp(&priority(b))
            .then_with(|| b.modified_unix.cmp(&a.modified_unix))
            .then_with(|| a.rel_display.cmp(&b.rel_display))
    });
    Ok(entries)
}

#[cfg(feature = "slint")]
fn format_bytes(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else {
        format!("{:.1} KB", size as f64 / 1024.0)
    }
}

#[cfg(feature = "slint")]
fn rgb(t: (u8, u8, u8)) -> slint::Rgb8Pixel {
    slint::Rgb8Pixel { r: t.0, g: t.1, b: t.2 }
}

#[cfg(feature = "slint")]
struct Canvas<'a> {
    px: &'a mut [slint::Rgb8Pixel],
    w: u32,
    h: u32,
}

#[cfg(feature = "slint")]
impl Canvas<'_> {
    fn fill_rect(&mut self, x: u32, y: u32, rw: u32, rh: u32, color: slint::Rgb8Pixel) {
        let x1 = (x + rw).min(self.w);
        let y1 = (y + rh).min(self.h);
        for py in y..y1 {
            let row = (py * self.w) as usize;
            for px in x..x1 {
                self.px[row + px as usize] = color;
            }
        }
    }

    fn draw_frame(&mut self, x: u32, y: u32, rw: u32, rh: u32, color: slint::Rgb8Pixel) {
        if rw == 0 || rh == 0 {
            return;
        }
        self.fill_rect(x, y, rw, 1, color);
        self.fill_rect(x, y + rh - 1, rw, 1, color);
        self.fill_rect(x, y, 1, rh, color);
        self.fill_rect(x + rw - 1, y, 1, rh, color);
    }

    fn draw_text(
        &mut self,
        font: &flipper_ui::BitmapFont,
        text: &str,
        x: i32,
        y: i32,
        color: slint::Rgb8Pixel,
    ) {
        let clean = flipper_ui::font::ascii(text);
        let (w, h) = (self.w, self.h);
        font.for_each_pixel(&clean, x, y, |px, py| {
            if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                self.px[(py as u32 * w + px as u32) as usize] = color;
            }
        });
    }
}

#[cfg(feature = "slint")]
#[allow(clippy::too_many_arguments)]
pub fn render_split_frame(
    file_name: &str,
    source_tag: &str,
    plan: &TransferPlan,
    frame_idx: usize,
    fps: u8,
    playing: bool,
    density: Density,
) -> slint::Image {
    use flipper_ui::font::{self, ROW_ACTIVE, TITLE};
    let panel_w = u32::from(flipper_ui::PANEL_W);
    let panel_h = u32::from(flipper_ui::PANEL_H);
    let pal = flipper_ui::theme_choice::current().palette();
    let ground = rgb(pal.white);
    let ink = rgb(pal.black);
    let dim = rgb(pal.status_dim);
    let rule = rgb(pal.divider);
    let accent = rgb(pal.accent);
    let bar_bg = rgb(pal.bar_bg);
    let bar_fg = rgb(pal.bar_fg);
    let qr_white = slint::Rgb8Pixel { r: 255, g: 255, b: 255 };
    let qr_black = slint::Rgb8Pixel { r: 0, g: 0, b: 0 };

    let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(panel_w, panel_h);
    let mut canvas = Canvas { px: buffer.make_mut_slice(), w: panel_w, h: panel_h };
    canvas.px.fill(ground);

    canvas.draw_frame(1, 1, QR_CANVAS_MAX + 2, QR_CANVAS_MAX + 2, rule);
    canvas.fill_rect(QR_CANVAS_X, QR_CANVAS_Y, QR_CANVAS_MAX, QR_CANVAS_MAX, qr_white);

    let total = plan.frames.len().max(1);
    let idx = frame_idx.min(total - 1);
    if let Some(frame) = plan.frames.get(idx) {
        let scale = frame.module_px;
        let ox = QR_CANVAS_X + frame.inset_px;
        let oy = QR_CANVAS_Y + frame.inset_px;
        for my in 0..frame.modules {
            for mx in 0..frame.modules {
                if frame.code.get_module(mx as i32, my as i32) {
                    canvas.fill_rect(
                        ox + mx as u32 * scale,
                        oy + my as u32 * scale,
                        scale,
                        scale,
                        qr_black,
                    );
                }
            }
        }
    }

    let rx = 172u32;
    let ry = 2u32;
    let rw = panel_w - rx - 2;
    let rh = panel_h - 4;
    let tx = (rx + 4) as i32;
    let text_budget = (rw - 8) as i32;
    canvas.draw_frame(rx, ry, rw, rh, rule);

    canvas.fill_rect(rx + 1, ry + 1, rw - 2, 14, bar_bg);
    canvas.draw_text(&TITLE, "QR FERRY", tx, 3, bar_fg);
    let mode_badge = match plan.mode {
        FrameMode::RawSingle => "RAW",
        FrameMode::Chunked => "CZQR1",
    };
    let badge_w = i32::from(TITLE.text_width(mode_badge));
    canvas.draw_text(&TITLE, mode_badge, (rx + rw - 4) as i32 - badge_w, 3, bar_fg);

    let fit_name = font::fit(&font::ascii(file_name), text_budget);
    canvas.draw_text(&ROW_ACTIVE, &fit_name, tx, 18, ink);
    let meta = format!("{}  {}", format_bytes(plan.byte_len as u64), source_tag);
    let fit_meta = font::fit(&meta, text_budget);
    canvas.draw_text(&TITLE, &fit_meta, tx, 33, dim);
    canvas.fill_rect(rx + 1, 46, rw - 2, 1, rule);

    let frame_str = format!("Frame {}/{}", idx + 1, total);
    canvas.draw_text(&ROW_ACTIVE, &frame_str, tx, 49, accent);
    let bar_x = rx + 4;
    let bar_y = 65u32;
    let bar_w = rw - 8;
    let bar_h = 7u32;
    canvas.draw_frame(bar_x, bar_y, bar_w, bar_h, rule);
    let fill_w = ((bar_w - 2) * (idx as u32 + 1)) / total as u32;
    canvas.fill_rect(bar_x + 1, bar_y + 1, fill_w.max(1), bar_h - 2, accent);

    let crc_line = format!("CRC32 {}", plan.crc32_hex);
    canvas.draw_text(&TITLE, &crc_line, tx, 76, ink);
    canvas.fill_rect(rx + 1, 90, rw - 2, 1, rule);

    let state_line = if total == 1 {
        "State STATIC 1/1".to_string()
    } else if playing {
        format!("State PLAY {fps} FPS")
    } else {
        format!("State PAUSE {fps} FPS")
    };
    canvas.draw_text(&TITLE, &state_line, tx, 93, ink);
    let ver_str = plan
        .frames
        .get(idx)
        .map(|f| format!("Mode  {} V{}", density.label(), f.version))
        .unwrap_or_else(|| format!("Mode  {}", density.label()));
    canvas.draw_text(&TITLE, &font::fit(&ver_str, text_budget), tx, 106, ink);
    canvas.fill_rect(rx + 1, 120, rw - 2, 1, rule);

    canvas.draw_text(&TITLE, "L/R Step  Spc/Ent Play", tx, 124, dim);
    canvas.draw_text(&TITLE, "[5] FPS   [7] 3px/2px", tx, 137, dim);
    canvas.draw_text(&TITLE, "Esc Back", tx, 150, accent);

    slint::Image::from_rgb8(buffer)
}

#[cfg(feature = "slint")]
struct ExportState {
    file_name: String,
    source_tag: String,
    raw_bytes: Vec<u8>,
    plan: TransferPlan,
    frame_idx: usize,
    fps: u8,
    playing: bool,
    last_tick: std::time::Instant,
    cached_image: Option<slint::Image>,
}

#[cfg(feature = "slint")]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FerryKeyResult {
    Handled,
    ExitToMenu,
}

#[cfg(feature = "slint")]
pub struct QrFerryScreen {
    entries: Vec<FerryFileEntry>,
    selected: usize,
    density: Density,
    vault_locked: bool,
    notice: Option<String>,
    export: std::cell::RefCell<Option<ExportState>>,
    dirty: std::cell::Cell<bool>,
}

#[cfg(feature = "slint")]
impl QrFerryScreen {
    pub fn open() -> Self {
        let mut s = Self {
            entries: Vec::new(),
            selected: 0,
            density: Density::Safe3px,
            vault_locked: false,
            notice: None,
            export: std::cell::RefCell::new(None),
            dirty: std::cell::Cell::new(true),
        };
        s.refresh();
        s
    }

    pub fn open_demo_export() -> Self {
        let mut s = Self {
            entries: Vec::new(),
            selected: 0,
            density: Density::Dense2px,
            vault_locked: false,
            notice: None,
            export: std::cell::RefCell::new(None),
            dirty: std::cell::Cell::new(true),
        };
        let sample = b"[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.55.0.2/32\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\nEndpoint = 198.51.100.10:51820\nAllowedIPs = 0.0.0.0/0\n";
        let _ = s.start_export_bytes("wg0.conf", "[ACT]", sample.to_vec());
        s
    }

    pub fn refresh(&mut self) {
        if super::render_demo::on() {
            self.vault_locked = false;
            self.entries = vec![
                FerryFileEntry {
                    path: PathBuf::from("sessions/ops-20261222-1643/artifacts/notes/nmap.log"),
                    rel_display: "sessions/ops-20261222-1643/artifacts/notes/nmap.log".into(),
                    file_name: "nmap.log".into(),
                    size: 412,
                    oversized: false,
                    active_session_item: true,
                    is_note: true,
                    modified_unix: 20,
                },
                FerryFileEntry {
                    path: PathBuf::from("sessions/ops-20261222-1643/REPORT.md"),
                    rel_display: "sessions/ops-20261222-1643/REPORT.md".into(),
                    file_name: "REPORT.md".into(),
                    size: 1620,
                    oversized: false,
                    active_session_item: true,
                    is_note: false,
                    modified_unix: 19,
                },
                FerryFileEntry {
                    path: PathBuf::from("pcap/capture.pcap"),
                    rel_display: "pcap/capture.pcap".into(),
                    file_name: "capture.pcap".into(),
                    size: 18432,
                    oversized: true,
                    active_session_item: false,
                    is_note: false,
                    modified_unix: 10,
                },
            ];
            self.selected = self.selected.min(self.entries.len().saturating_sub(1));
            self.dirty.set(true);
            return;
        }
        let (captures_root, check_sys_vault) = session::default_captures_root();
        let hub_path = session::default_hub_path();
        match discover_captures_in(&captures_root, &hub_path, check_sys_vault) {
            Ok(list) => {
                self.vault_locked = false;
                self.entries = list;
                self.selected = self.selected.min(self.entries.len().saturating_sub(1));
            }
            Err(SessionError::VaultLocked) => {
                self.vault_locked = true;
                self.entries.clear();
                self.selected = 0;
                self.notice = Some("VAULT LOCKED".into());
            }
            Err(e) => {
                self.notice = Some(e.to_string());
            }
        }
        self.dirty.set(true);
    }

    pub fn take_dirty(&self) -> bool {
        if let Some(ex) = self.export.borrow_mut().as_mut() {
            let total = ex.plan.frames.len();
            if ex.playing && total > 1 {
                let period = std::time::Duration::from_millis(1000 / u64::from(ex.fps.max(1)));
                if ex.last_tick.elapsed() >= period {
                    ex.last_tick = std::time::Instant::now();
                    ex.frame_idx = (ex.frame_idx + 1) % total;
                    ex.cached_image = None;
                    self.dirty.set(true);
                }
            }
        }
        self.dirty.replace(false)
    }

    pub fn export_image(&self) -> Option<slint::Image> {
        let density = self.density;
        let mut borrow = self.export.borrow_mut();
        let ex = borrow.as_mut()?;
        if ex.cached_image.is_none() {
            ex.cached_image = Some(render_split_frame(
                &ex.file_name,
                &ex.source_tag,
                &ex.plan,
                ex.frame_idx,
                ex.fps,
                ex.playing,
                density,
            ));
        }
        ex.cached_image.clone()
    }

    fn header_row_count(&self) -> usize {
        if self.notice.is_some() || self.vault_locked {
            2
        } else {
            1
        }
    }

    pub fn selected_row(&self) -> i32 {
        if self.export.borrow().is_some() || self.entries.is_empty() {
            return -1;
        }
        (self.header_row_count() + self.selected) as i32
    }

    pub fn buttons(&self) -> [&'static str; 5] {
        if self.export.borrow().is_some() {
            return ["", "", "", "", ""];
        }
        let can_export = self.entries.get(self.selected).is_some_and(|e| !e.oversized);
        ["Back", "Refresh", "", self.density.short_label(), if can_export { "Export" } else { "" }]
    }

    pub fn rows(&self) -> Vec<flipper_ui::ui::DetailRow> {
        use flipper_ui::font::ROW;
        use flipper_ui::theme::metric::MARGIN_H;
        use flipper_ui::ui::DetailRow;

        let make = |kind: i32, label: &str, value: &str, dim: bool| DetailRow {
            kind,
            label: label.into(),
            value: value.into(),
            percent: 0,
            dim,
        };
        let mut out = Vec::new();
        out.push(make(
            0,
            &format!("Captures (<=4KB, {})", self.density.short_label()),
            &format!("{} file(s)", self.entries.len()),
            false,
        ));
        if self.vault_locked {
            out.push(make(3, "VAULT LOCKED - unlock Storage Vault", "", false));
            return out;
        }
        if let Some(msg) = &self.notice {
            out.push(make(3, msg, "", false));
        }
        if self.entries.is_empty() {
            out.push(make(3, "No files found under ~/captures/", "", true));
            return out;
        }
        let room = i32::from(flipper_ui::PANEL_W) - 2 * MARGIN_H - 8;
        for entry in &self.entries {
            let prefix = if entry.oversized {
                "[>4KB] "
            } else if entry.active_session_item && entry.is_note {
                "[NOTE] "
            } else if entry.active_session_item {
                "[SESS] "
            } else {
                ""
            };
            let tail = format!(" ({})", format_bytes(entry.size));
            let name_budget =
                (room - i32::from(ROW.text_width(prefix)) - i32::from(ROW.text_width(&tail)))
                    .max(24);
            let shown_name = fit_row_font(&entry.file_name, name_budget);
            let label = format!("{prefix}{shown_name}{tail}");
            out.push(make(11, &label, "", entry.oversized));
        }
        out
    }

    fn start_export_bytes(
        &mut self,
        file_name: &str,
        source_tag: &str,
        bytes: Vec<u8>,
    ) -> Result<(), FerryError> {
        let plan = plan_transfer(&bytes, self.density)?;
        let playing = plan.frames.len() > 1;
        *self.export.borrow_mut() = Some(ExportState {
            file_name: file_name.to_string(),
            source_tag: source_tag.to_string(),
            raw_bytes: bytes,
            plan,
            frame_idx: 0,
            fps: 2,
            playing,
            last_tick: std::time::Instant::now(),
            cached_image: None,
        });
        self.notice = None;
        self.dirty.set(true);
        Ok(())
    }

    fn open_selected(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if entry.oversized {
            self.notice = Some(format!(
                "Oversized: {} ({} > 4 KB max)",
                entry.file_name,
                format_bytes(entry.size)
            ));
            self.dirty.set(true);
            return;
        }
        let bytes = match fs::read(&entry.path) {
            Ok(b) => b,
            Err(e) if session::is_vault_locked_io(&e) => {
                self.vault_locked = true;
                self.notice = Some("VAULT LOCKED".into());
                self.dirty.set(true);
                return;
            }
            Err(e) => {
                self.notice = Some(format!("Read error: {e}"));
                self.dirty.set(true);
                return;
            }
        };
        let tag = if entry.active_session_item {
            "[SESS]"
        } else if entry.is_note {
            "[NOTE]"
        } else {
            "captures"
        };
        if let Err(err) = self.start_export_bytes(&entry.file_name, tag, bytes) {
            self.notice = Some(err.to_string());
            self.dirty.set(true);
        }
    }

    pub fn handle_key(&mut self, key: flipper_ui::FlipperKey) -> FerryKeyResult {
        use flipper_ui::FlipperKey;
        if self.export.borrow().is_some() {
            let mut close_export = false;
            if let Some(ex) = self.export.borrow_mut().as_mut() {
                let total = ex.plan.frames.len().max(1);
                match key {
                    FlipperKey::Back | FlipperKey::Escape => {
                        close_export = true;
                    }
                    FlipperKey::Left => {
                        ex.playing = false;
                        ex.frame_idx = (ex.frame_idx + total - 1) % total;
                        ex.cached_image = None;
                        self.dirty.set(true);
                    }
                    FlipperKey::Right => {
                        ex.playing = false;
                        ex.frame_idx = (ex.frame_idx + 1) % total;
                        ex.cached_image = None;
                        self.dirty.set(true);
                    }
                    FlipperKey::Ok | FlipperKey::Power | FlipperKey::Run => {
                        if total > 1 {
                            ex.playing = !ex.playing;
                            ex.last_tick = std::time::Instant::now();
                            ex.cached_image = None;
                            self.dirty.set(true);
                        }
                    }
                    FlipperKey::View | FlipperKey::Up => {
                        ex.fps = match ex.fps {
                            1 => 2,
                            2 => 4,
                            _ => 1,
                        };
                        ex.last_tick = std::time::Instant::now();
                        ex.cached_image = None;
                        self.dirty.set(true);
                    }
                    FlipperKey::Edit | FlipperKey::Down => {
                        let next_density = self.density.toggle();
                        if let Ok(new_plan) = plan_transfer(&ex.raw_bytes, next_density) {
                            self.density = next_density;
                            ex.plan = new_plan;
                            ex.frame_idx = 0;
                            ex.playing = ex.plan.frames.len() > 1;
                            ex.last_tick = std::time::Instant::now();
                            ex.cached_image = None;
                            self.dirty.set(true);
                        }
                    }
                    _ => {}
                }
            }
            if close_export {
                *self.export.borrow_mut() = None;
                self.dirty.set(true);
            }
            return FerryKeyResult::Handled;
        }

        let count = self.entries.len();
        match key {
            FlipperKey::Back | FlipperKey::Escape => return FerryKeyResult::ExitToMenu,
            FlipperKey::Up if count > 0 => {
                self.selected = (self.selected + count - 1) % count;
                self.notice = None;
                self.dirty.set(true);
            }
            FlipperKey::Down if count > 0 => {
                self.selected = (self.selected + 1) % count;
                self.notice = None;
                self.dirty.set(true);
            }
            FlipperKey::View => {
                self.notice = None;
                self.refresh();
            }
            FlipperKey::Edit => {
                self.density = self.density.toggle();
                self.dirty.set(true);
            }
            FlipperKey::Ok | FlipperKey::Run => self.open_selected(),
            _ => {}
        }
        FerryKeyResult::Handled
    }
}

#[cfg(feature = "slint")]
fn fit_row_font(text: &str, budget: i32) -> String {
    use flipper_ui::font::{ascii, ROW};
    let clean = ascii(text);
    if i32::from(ROW.text_width(&clean)) <= budget {
        return clean;
    }
    let tail_w = i32::from(ROW.text_width(".."));
    let mut out = String::new();
    for ch in clean.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        if i32::from(ROW.text_width(&probe)) + tail_w > budget {
            break;
        }
        out = probe;
    }
    out.push_str("..");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("cz-ferry-test-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn crc32_and_base64_match_standard_vectors() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_hex(b"123456789"), "cbf43926");
        for len in [0usize, 1, 2, 3, 4, 71, 72, 240, 1025, 4096] {
            let data: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(37) & 0xFF) as u8).collect();
            let enc = base64_encode(&data);
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, data, "len={len}");
        }
        assert_eq!(base64_decode("abc"), Err(FerryError::InvalidBase64));
    }

    #[test]
    fn utf8_payload_uses_raw_single_frame_when_fitting_at_2px_or_3px() {
        let ssh_pub = b"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f kali@cz";
        let safe = plan_transfer(ssh_pub, Density::Safe3px).unwrap();
        assert_eq!(safe.mode, FrameMode::RawSingle);
        assert_eq!(safe.frames.len(), 1);
        assert_eq!(safe.frames[0].payload.as_bytes(), ssh_pub);
        assert!(safe.frames[0].module_px >= 3);
        assert_eq!(reassemble_frames(&[safe.frames[0].payload.as_str()]).unwrap(), ssh_pub);

        let wg_cfg = b"[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.55.0.2/32\nDNS = 1.1.1.1\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\nEndpoint = 198.51.100.10:51820\nAllowedIPs = 0.0.0.0/0\n";
        let dense = plan_transfer(wg_cfg, Density::Dense2px).unwrap();
        assert_eq!(dense.mode, FrameMode::RawSingle);
        assert_eq!(dense.frames.len(), 1);
        assert!(dense.frames[0].module_px >= 2);
        assert_eq!(reassemble_frames(&[dense.frames[0].payload.as_str()]).unwrap(), wg_cfg);
    }

    #[test]
    fn multiframe_4kb_chunking_and_out_of_order_reassembly() {
        assert_eq!(
            plan_transfer(&vec![0x42u8; MAX_FERRY_BYTES + 1], Density::Dense2px).err(),
            Some(FerryError::Oversized(MAX_FERRY_BYTES + 1))
        );

        for density in [Density::Safe3px, Density::Dense2px] {
            for len in [0usize, 1, 72, 240, 1023, MAX_FERRY_BYTES] {
                // Not UTF-8, so it is never a plain code.
                let data: Vec<u8> = (0..len).map(|i| ((i * 131 + 0x80) & 0xFF) as u8).collect();
                let plan = plan_transfer(&data, density).unwrap();
                assert_eq!(plan.mode, FrameMode::Chunked);
                assert!(!plan.frames.is_empty());
                for (i, frame) in plan.frames.iter().enumerate() {
                    let expected_prefix =
                        format!("CZQR1|{}/{}|{}|", i + 1, plan.frames.len(), plan.crc32_hex);
                    assert!(frame.payload.starts_with(&expected_prefix), "frame={}", frame.payload);
                }
                let reversed: Vec<&str> =
                    plan.frames.iter().rev().map(|f| f.payload.as_str()).collect();
                assert_eq!(reassemble_frames(&reversed).unwrap(), data);
            }
        }

        let payload: Vec<u8> = (0..600).map(|i| (i & 0xFF) as u8).collect();
        let plan = plan_transfer(&payload, Density::Dense2px).unwrap();
        assert!(plan.frames.len() >= 3);
        let missing_second: Vec<&str> = plan
            .frames
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 1)
            .map(|(_, f)| f.payload.as_str())
            .collect();
        assert_eq!(reassemble_frames(&missing_second), Err(FerryError::MissingFrame(2)));

        let mut bad_crc = plan.frames.iter().map(|f| f.payload.clone()).collect::<Vec<_>>();
        let orig_crc = &plan.crc32_hex;
        let fake_crc = if orig_crc == "00000000" { "ffffffff" } else { "00000000" };
        for s in &mut bad_crc {
            *s = s.replacen(orig_crc, fake_crc, 1);
        }
        let bad_refs: Vec<&str> = bad_crc.iter().map(String::as_str).collect();
        assert!(matches!(reassemble_frames(&bad_refs), Err(FerryError::ChecksumMismatch { .. })));
    }

    #[test]
    fn vertical_170px_bounding_and_4_module_quiet_zone_assertions() {
        let data: Vec<u8> = (0..MAX_FERRY_BYTES).map(|i| ((i * 19 + 0x91) & 0xFF) as u8).collect();
        for density in [Density::Safe3px, Density::Dense2px] {
            let plan = plan_transfer(&data, density).unwrap();
            for frame in &plan.frames {
                assert!(frame.canvas_px <= 166);
                assert!(frame.module_px >= density.min_module_px());
                assert!(frame.inset_px >= QUIET_MODULES * frame.module_px);
                let bottom_px =
                    QR_CANVAS_Y + frame.inset_px + frame.modules as u32 * frame.module_px;
                let right_px =
                    QR_CANVAS_X + frame.inset_px + frame.modules as u32 * frame.module_px;
                assert!(
                    bottom_px + QUIET_MODULES * frame.module_px <= u32::from(flipper_ui::PANEL_H)
                );
                assert!(
                    right_px + QUIET_MODULES * frame.module_px <= u32::from(flipper_ui::PANEL_H)
                );
            }
        }

        #[cfg(feature = "slint")]
        {
            let plan = plan_transfer(&data, Density::Dense2px).unwrap();
            let img =
                render_split_frame("capture.bin", "[SESS]", &plan, 0, 2, true, Density::Dense2px)
                    .to_rgb8()
                    .unwrap();
            assert_eq!(img.width(), u32::from(flipper_ui::PANEL_W));
            assert_eq!(img.height(), u32::from(flipper_ui::PANEL_H));
            let scale = plan.frames[0].module_px;
            let quiet = QUIET_MODULES * scale;
            let pixels = img.as_slice();
            let mut dark_count = 0usize;
            for y in QR_CANVAS_Y..QR_CANVAS_Y + QR_CANVAS_MAX {
                for x in QR_CANVAS_X..QR_CANVAS_X + QR_CANVAS_MAX {
                    let p = pixels[(y * img.width() + x) as usize];
                    if p.r == 0 && p.g == 0 && p.b == 0 {
                        dark_count += 1;
                        assert!(x >= QR_CANVAS_X + quiet, "left quiet zone clipped at x={x}");
                        assert!(
                            x < QR_CANVAS_X + QR_CANVAS_MAX - quiet,
                            "right quiet zone clipped at x={x}"
                        );
                        assert!(y >= QR_CANVAS_Y + quiet, "top quiet zone clipped at y={y}");
                        assert!(
                            y < QR_CANVAS_Y + QR_CANVAS_MAX - quiet,
                            "bottom quiet zone clipped at y={y}"
                        );
                        assert!(y < u32::from(flipper_ui::PANEL_H));
                    }
                }
            }
            assert!(dark_count > 0, "expected QR modules inside left canvas");
        }
    }

    #[test]
    fn browser_prioritizes_active_session_and_marks_oversized_files() {
        let root = tmp_dir("browse");
        let caps = root.join("captures");
        let hub_path = root.join("cz-targets.json");

        session::start_session_in(&caps, &hub_path, Some("active-op"), false).unwrap();
        fs::create_dir_all(caps.join("notes")).unwrap();
        fs::create_dir_all(caps.join("misc")).unwrap();

        fs::write(caps.join("sessions/active-op/artifacts/notes/active-note.log"), b"hi").unwrap();
        fs::write(caps.join("sessions/active-op/artifacts/data.txt"), b"data").unwrap();
        fs::write(caps.join("notes/general.log"), b"note").unwrap();
        fs::write(caps.join("misc/small.txt"), b"small").unwrap();
        fs::write(caps.join("misc/huge.bin"), vec![0u8; 5000]).unwrap();

        let list = discover_captures_in(&caps, &hub_path, false).unwrap();
        assert_eq!(list.len(), 5);
        assert!(list[0].active_session_item && list[0].is_note);
        assert_eq!(list[0].file_name, "active-note.log");
        assert!(list[1].active_session_item && !list[1].is_note);
        assert_eq!(list[1].file_name, "data.txt");
        assert_eq!(list[2].file_name, "general.log");
        assert_eq!(list[3].file_name, "small.txt");
        assert_eq!(list[4].file_name, "huge.bin");
        assert!(list[4].oversized);
        assert!(!list[0].oversized);

        fs::remove_dir_all(root).unwrap();
    }
}
