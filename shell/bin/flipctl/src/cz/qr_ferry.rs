//! QR Ferry: small files from `~/captures` as QR codes, for a phone to scan.
//!
//! A short text is one plain code. Anything else becomes a loop of codes for
//! qrs, <https://github.com/qifi-dev/qrs>.

use std::fmt;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};

use super::session::{self, SessionError};

pub const MAX_FERRY_BYTES: usize = 4096;
#[cfg_attr(not(feature = "slint"), allow(dead_code))]
pub const RECEIVER_URL: &str = "https://qrss.netlify.app/scan";
/// The panel height, less a frame and a margin of 1 px each.
pub const QR_CANVAS_MAX: u32 = 166;
pub const QR_CANVAS_X: u32 = 2;
pub const QR_CANVAS_Y: u32 = 2;
pub const QUIET_MODULES: u32 = 4;

/// Five `u32`: how many parts are mixed in this one, which part, all parts, all bytes, checksum.
const QRS_HEADER_BYTES: usize = 20;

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

    /// A multiple of 3 with the header, so Base64 needs no padding.
    pub const fn raw_chunk_bytes(self) -> usize {
        match self {
            Self::Safe3px => 90 - QRS_HEADER_BYTES,
            Self::Dense2px => 270 - QRS_HEADER_BYTES,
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
pub enum FerryError {
    Oversized(usize),
    EncodeFailed,
}

impl fmt::Display for FerryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oversized(n) => write!(f, "file too large ({n} B > {MAX_FERRY_BYTES} B max)"),
            Self::EncodeFailed => f.write_str("QR encoding failed"),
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

/// qrs reads the bytes of the JSON as Latin-1, so all other characters are escaped.
fn qrs_file(file_name: &str, data: &[u8]) -> Vec<u8> {
    let mut name = String::new();
    for unit in file_name.encode_utf16() {
        match u8::try_from(unit).ok().map(char::from) {
            Some(c) if (c == ' ' || c.is_ascii_graphic()) && c != '"' && c != '\\' => name.push(c),
            _ => name.push_str(&format!("\\u{unit:04x}")),
        }
    }
    let meta = format!("{{\"filename\":\"{name}\"}}");
    let mut out = Vec::with_capacity(8 + meta.len() + data.len());
    for part in [meta.as_bytes(), data] {
        out.extend((part.len() as u32).to_be_bytes());
        out.extend(part);
    }
    out
}

/// qrs also reads mixed parts (a fountain code). For a few parts in a loop, plain ones do.
fn qrs_codes(file: &[u8], part_bytes: usize) -> Vec<String> {
    let total = file.len().div_ceil(part_bytes) as u32;
    let checksum = crc32(file) ^ total;
    file.chunks(part_bytes)
        .zip(0u32..)
        .map(|(part, index)| {
            let header = [1, index, total, file.len() as u32, checksum];
            let mut code: Vec<u8> = header.iter().flat_map(|n| n.to_le_bytes()).collect();
            code.extend(part);
            code.resize(QRS_HEADER_BYTES + part_bytes, 0);
            base64_encode(&code)
        })
        .collect()
}

/// UTF-8 text that fits is one plain code, so any phone scanner can import it.
pub fn plan_transfer(
    file_name: &str,
    data: &[u8],
    density: Density,
) -> Result<TransferPlan, FerryError> {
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

    let frames = qrs_codes(&qrs_file(file_name, data), density.raw_chunk_bytes())
        .iter()
        .map(|code| encode_bounded(code, density.max_version(), density.min_module_px()))
        .collect::<Option<Vec<_>>>()
        .ok_or(FerryError::EncodeFailed)?;
    Ok(TransferPlan { mode: FrameMode::Chunked, crc32_hex: crc, byte_len: data.len(), frames })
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
    pub in_ram: bool,
    pub modified_unix: u64,
}

impl FerryFileEntry {
    /// The folder, without the parts that all sessions share.
    #[cfg(feature = "slint")]
    fn place(&self) -> Option<String> {
        let (folder, _) = self.rel_display.rsplit_once('/')?;
        let folder = folder.strip_prefix("sessions/").unwrap_or(folder);
        Some(folder.replacen("/artifacts", "", 1))
    }
}

/// `place/name` in `budget` pixels. The place gets shorter first, from its start: the
/// times at the end tell sessions apart.
#[cfg(feature = "slint")]
fn shown_name(place: Option<&str>, name: &str, budget: i32) -> String {
    use flipper_ui::font::{ascii, fit_in, ROW};
    let fits = |text: &str| i32::from(ROW.text_width(text)) <= budget;
    let name = ascii(name);
    if let Some(place) = place.map(ascii) {
        let whole = format!("{place}/{name}");
        if fits(&whole) {
            return whole;
        }
        for (at, _) in place.char_indices().skip(1) {
            let cut = format!("..{}/{name}", &place[at..]);
            if fits(&cut) {
                return cut;
            }
        }
    }
    fit_in(&ROW, &name, budget)
}

fn walk_ferry_tree(
    root: &Path,
    active_prefix: Option<&str>,
    in_ram: bool,
    bail_on_locked: bool,
    entries: &mut Vec<FerryFileEntry>,
) -> Result<(), SessionError> {
    if !root.exists() {
        return Ok(());
    }
    if fs::symlink_metadata(root).map(|m| m.file_type().is_symlink()).unwrap_or(true) {
        return Ok(());
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH || entries.len() >= MAX_BROWSE_ENTRIES {
            break;
        }
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if bail_on_locked && session::is_vault_locked_io(&e) => {
                return Err(SessionError::VaultLocked);
            }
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
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let file_name = name.to_string_lossy().into_owned();
                let size = meta.len();
                let oversized = size > MAX_FERRY_BYTES as u64;
                let active_session_item =
                    !in_ram && active_prefix.is_some_and(|p| rel_display.starts_with(p));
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
                    in_ram,
                    modified_unix,
                });
            }
        }
    }
    Ok(())
}

fn sort_ferry_entries(entries: &mut [FerryFileEntry]) {
    let priority = |e: &FerryFileEntry| -> u8 {
        if e.oversized {
            if e.active_session_item || e.in_ram {
                5
            } else {
                6
            }
        } else if e.active_session_item && e.is_note {
            0
        } else if e.active_session_item {
            1
        } else if e.in_ram {
            2
        } else if e.is_note {
            3
        } else {
            4
        }
    };
    entries.sort_by(|a, b| {
        priority(a)
            .cmp(&priority(b))
            .then_with(|| b.modified_unix.cmp(&a.modified_unix))
            .then_with(|| a.rel_display.cmp(&b.rel_display))
    });
}

/// Discovers staged RAM loot when locked, or persisted captures plus any remaining RAM loot when open.
pub fn discover_ferry_with_loot(
    captures_root: &Path,
    loot_root: &Path,
    hub_path: &Path,
    check_sys_vault: bool,
) -> Result<(Vec<FerryFileEntry>, bool), SessionError> {
    let locked = if check_sys_vault {
        cz_hub::loot::is_vault_locked()
    } else {
        std::env::var("CZ_MOCK_VAULT").ok().is_some_and(|v| v.trim().eq_ignore_ascii_case("locked"))
    };
    let mut entries = Vec::new();
    if locked {
        walk_ferry_tree(loot_root, None, true, false, &mut entries)?;
        sort_ferry_entries(&mut entries);
        return Ok((entries, true));
    }
    let active = session::active_session_in(hub_path);
    let active_prefix = active.as_deref().map(|s| format!("sessions/{s}/"));
    match walk_ferry_tree(captures_root, active_prefix.as_deref(), false, true, &mut entries) {
        Ok(()) => {
            if loot_root != captures_root {
                let _ = walk_ferry_tree(loot_root, None, true, false, &mut entries);
            }
            sort_ferry_entries(&mut entries);
            Ok((entries, false))
        }
        Err(SessionError::VaultLocked) => {
            entries.clear();
            walk_ferry_tree(loot_root, None, true, false, &mut entries)?;
            sort_ferry_entries(&mut entries);
            Ok((entries, true))
        }
        Err(e) => Err(e),
    }
}

/// The active session's files first, then notes.
#[cfg(test)]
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
    let active = session::active_session_in(hub_path);
    let active_prefix = active.as_deref().map(|s| format!("sessions/{s}/"));
    let mut entries = Vec::new();
    walk_ferry_tree(captures_root, active_prefix.as_deref(), false, true, &mut entries)?;
    sort_ferry_entries(&mut entries);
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
        FrameMode::Chunked => "QRS",
    };
    let badge_w = i32::from(TITLE.text_width(mode_badge));
    canvas.draw_text(&TITLE, mode_badge, (rx + rw - 4) as i32 - badge_w, 3, bar_fg);

    let fit_name = font::fit_in(&ROW_ACTIVE, &font::ascii(file_name), text_budget);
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
const DEFAULT_FPS: u8 = 2;

#[cfg(feature = "slint")]
pub struct QrFerryScreen {
    entries: Vec<FerryFileEntry>,
    selected: usize,
    density: Density,
    /// Codes each second.
    fps: u8,
    vault_locked: bool,
    /// Waits for [`QrFerryScreen::take_notice`].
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
            fps: DEFAULT_FPS,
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
            fps: DEFAULT_FPS,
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
                    in_ram: false,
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
                    in_ram: false,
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
                    in_ram: false,
                    modified_unix: 10,
                },
            ];
            self.selected = self.selected.min(self.entries.len().saturating_sub(1));
            self.dirty.set(true);
            return;
        }
        let (captures_root, check_sys_vault) = session::default_captures_root();
        let loot_root = cz_hub::loot::tmpfs_base();
        let hub_path = session::default_hub_path();
        match discover_ferry_with_loot(&captures_root, &loot_root, &hub_path, check_sys_vault) {
            Ok((list, locked)) => {
                self.vault_locked = locked;
                self.entries = list;
                self.selected = self.selected.min(self.entries.len().saturating_sub(1));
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
                let period = std::time::Duration::from_millis(1000 / u64::from(self.fps.max(1)));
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
                self.fps,
                ex.playing,
                density,
            ));
        }
        ex.cached_image.clone()
    }

    pub fn selected_row(&self) -> i32 {
        if self.export.borrow().is_some() || self.entries.is_empty() {
            return -1;
        }
        // Below the title.
        1 + self.selected as i32
    }

    /// What went wrong, for a dialog: a row of its own can be off the screen.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    pub fn buttons(&self) -> [&'static str; 5] {
        if self.export.borrow().is_some() {
            return ["", "", "", "", ""];
        }
        let can_export = self.entries.get(self.selected).is_some_and(|e| !e.oversized);
        [
            "Back",
            "Refresh",
            "Page",
            self.density.short_label(),
            if can_export { "Export" } else { "" },
        ]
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
        let title = if self.vault_locked {
            format!("RAM Loot [TMP] (<=4KB, {})", self.density.short_label())
        } else {
            format!("Captures (<=4KB, {})", self.density.short_label())
        };
        out.push(make(0, &title, &format!("{} file(s)", self.entries.len()), false));
        let room = i32::from(flipper_ui::PANEL_W) - 2 * MARGIN_H - 8;
        if self.entries.is_empty() {
            let empty = if self.vault_locked {
                "Vault locked; no RAM loot in cz-loot/"
            } else {
                "No files found under ~/captures/"
            };
            out.push(make(3, empty, "", true));
            return out;
        }
        let mut named = std::collections::HashMap::<&str, usize>::new();
        for entry in &self.entries {
            *named.entry(&entry.file_name).or_default() += 1;
        }
        for entry in &self.entries {
            let prefix = if entry.oversized && entry.in_ram {
                "[>4KB TMP] "
            } else if entry.oversized {
                "[>4KB] "
            } else if entry.in_ram {
                "[TMP] "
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
            let place = entry.place().filter(|_| named[entry.file_name.as_str()] > 1);
            let shown_name = shown_name(place.as_deref(), &entry.file_name, name_budget);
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
        let plan = plan_transfer(file_name, &bytes, self.density)?;
        let playing = plan.frames.len() > 1;
        *self.export.borrow_mut() = Some(ExportState {
            file_name: file_name.to_string(),
            source_tag: source_tag.to_string(),
            raw_bytes: bytes,
            plan,
            frame_idx: 0,
            playing,
            last_tick: std::time::Instant::now(),
            cached_image: None,
        });
        self.dirty.set(true);
        Ok(())
    }

    fn open_receiver(&mut self) {
        let url = RECEIVER_URL.as_bytes().to_vec();
        if let Err(err) = self.start_export_bytes("Receiver page", "for phone", url) {
            self.notice = Some(err.to_string());
            self.dirty.set(true);
        }
    }

    fn open_selected(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if entry.oversized {
            let size = format_bytes(entry.size);
            self.notice = Some(format!("{}\nhas {size}. The limit is 4 KB.", entry.file_name));
            self.dirty.set(true);
            return;
        }
        let read_res = {
            use std::io::Read;
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&entry.path)
                .and_then(|mut f| {
                    let mut buf = Vec::new();
                    f.read_to_end(&mut buf)?;
                    Ok(buf)
                })
        };
        let bytes = match read_res {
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
        let tag = if entry.in_ram {
            "[TMP]"
        } else if entry.active_session_item {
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
                    FlipperKey::View => {
                        self.fps = match self.fps {
                            1 => 2,
                            2 => 4,
                            _ => 1,
                        };
                        ex.last_tick = std::time::Instant::now();
                        ex.cached_image = None;
                        self.dirty.set(true);
                    }
                    FlipperKey::Edit => {
                        let next_density = self.density.toggle();
                        if let Ok(new_plan) =
                            plan_transfer(&ex.file_name, &ex.raw_bytes, next_density)
                        {
                            self.density = next_density;
                            ex.plan = new_plan;
                            ex.frame_idx = 0;
                            let was_one = total == 1;
                            ex.playing = ex.plan.frames.len() > 1 && (ex.playing || was_one);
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
        let page = flipper_ui::theme::count::DETAIL_VISIBLE_ROWS;
        if let Some(to) = key.jump(self.selected as i32, count as i32 - 1, page) {
            self.selected = to as usize;
            self.dirty.set(true);
        }
        match key {
            FlipperKey::Back | FlipperKey::Escape => return FerryKeyResult::ExitToMenu,
            FlipperKey::Up if count > 0 => {
                self.selected = (self.selected + count - 1) % count;
                self.dirty.set(true);
            }
            FlipperKey::Down if count > 0 => {
                self.selected = (self.selected + 1) % count;
                self.dirty.set(true);
            }
            FlipperKey::View => self.refresh(),
            FlipperKey::Edit => {
                self.density = self.density.toggle();
                self.dirty.set(true);
            }
            FlipperKey::Power => self.open_receiver(),
            FlipperKey::Ok | FlipperKey::Run => self.open_selected(),
            _ => {}
        }
        FerryKeyResult::Handled
    }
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
        for (data, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v")] {
            assert_eq!(base64_encode(data.as_bytes()), text);
        }
    }

    #[test]
    fn utf8_payload_uses_raw_single_frame_when_fitting_at_2px_or_3px() {
        let ssh_pub = b"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f kali@cz";
        let safe = plan_transfer("id.pub", ssh_pub, Density::Safe3px).unwrap();
        assert_eq!(safe.mode, FrameMode::RawSingle);
        assert_eq!(safe.frames.len(), 1);
        assert_eq!(safe.frames[0].payload.as_bytes(), ssh_pub);
        assert!(safe.frames[0].module_px >= 3);

        let wg_cfg = b"[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.55.0.2/32\nDNS = 1.1.1.1\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\nEndpoint = 198.51.100.10:51820\nAllowedIPs = 0.0.0.0/0\n";
        let dense = plan_transfer("wg0.conf", wg_cfg, Density::Dense2px).unwrap();
        assert_eq!(dense.mode, FrameMode::RawSingle);
        assert_eq!(dense.frames.len(), 1);
        assert!(dense.frames[0].module_px >= 2);
        assert_eq!(dense.frames[0].payload.as_bytes(), wg_cfg);
    }

    fn base64_bytes(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for four in text.as_bytes().chunks(4) {
            let n = four.iter().fold(0u32, |n, c| {
                n << 6 | B64_ENC.iter().position(|b| b == c).expect("no padding") as u32
            });
            out.extend(&n.to_be_bytes()[1..]);
        }
        out
    }

    /// `binaryToBlock`, `getDecoded` and `readFileHeaderMetaFromBuffer` of qrs, for plain parts.
    fn qrs_receive(codes: &[&str]) -> Option<(String, Vec<u8>)> {
        let mut parts = std::collections::BTreeMap::new();
        let mut header = [0u32; 5];
        for code in codes {
            let bytes = base64_bytes(code);
            for (n, four) in header.iter_mut().zip(bytes.chunks_exact(4)) {
                *n = u32::from_le_bytes(four.try_into().unwrap());
            }
            assert_eq!(header[0], 1);
            parts.insert(header[1], bytes[20..].to_vec());
        }
        let [_, _, total, len, checksum] = header;
        if parts.is_empty() || parts.len() != total as usize {
            return None;
        }
        let mut file: Vec<u8> = parts.into_values().flatten().collect();
        file.truncate(len as usize);
        assert_eq!(crc32(&file) ^ total, checksum);
        let take = |file: &mut Vec<u8>| {
            let rest = file.split_off(4);
            let len = u32::from_be_bytes(file[..].try_into().unwrap()) as usize;
            *file = rest;
            let rest = file.split_off(len);
            std::mem::replace(file, rest)
        };
        let meta = String::from_utf8(take(&mut file)).unwrap();
        let data = take(&mut file);
        assert!(file.is_empty());
        Some((meta, data))
    }

    #[test]
    fn a_file_is_codes_that_qrs_reads_in_any_order() {
        assert_eq!(
            plan_transfer("a", &[0x42; MAX_FERRY_BYTES + 1], Density::Dense2px).err(),
            Some(FerryError::Oversized(MAX_FERRY_BYTES + 1))
        );
        for density in [Density::Safe3px, Density::Dense2px] {
            for len in [0usize, 1, 70, 250, 1023, MAX_FERRY_BYTES] {
                // Not UTF-8, so it is never a plain code.
                let data: Vec<u8> = (0..len).map(|i| ((i * 131 + 0x80) & 0xFF) as u8).collect();
                let plan = plan_transfer("capture.bin", &data, density).unwrap();
                assert_eq!(plan.mode, FrameMode::Chunked);
                let mut codes: Vec<&str> =
                    plan.frames.iter().rev().map(|f| f.payload.as_str()).collect();
                let meta = r#"{"filename":"capture.bin"}"#.to_string();
                assert_eq!(qrs_receive(&codes), Some((meta, data)), "{density:?} {len}");
                codes.pop();
                assert_eq!(qrs_receive(&codes), None);
            }
        }
    }

    #[test]
    fn a_code_is_the_same_as_the_one_that_qrs_read() {
        let plan = plan_transfer("a.bin", &[0, 255], Density::Safe3px).unwrap();
        assert_eq!(
            plan.frames[0].payload,
            "AQAAAAAAAAABAAAAHgAAAKZG0WEAAAAUeyJmaWxlbmFtZSI6ImEuYmluIn0AAAACAP8AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        );
        let file = qrs_file("a\"\\é😀\n", b"");
        let meta = br#"{"filename":"a\u0022\u005c\u00e9\ud83d\ude00\u000a"}"#;
        assert_eq!(&file[4..file.len() - 4], meta);
    }

    #[cfg(feature = "slint")]
    #[test]
    fn key_6_shows_the_address_of_qrs() {
        let mut screen = QrFerryScreen::open();
        assert_eq!(screen.buttons()[2], "Page");
        screen.handle_key(flipper_ui::FlipperKey::Power);
        let export = screen.export.borrow();
        let plan = &export.as_ref().unwrap().plan;
        assert_eq!(plan.frames.len(), 1);
        assert_eq!(plan.frames[0].payload, RECEIVER_URL);
    }

    #[cfg(feature = "slint")]
    #[test]
    fn a_long_file_name_stays_inside_its_frame() {
        use flipper_ui::font::ROW;
        let name = format!("{}.pcap", "Wardrive_2026-12-24_".repeat(6));
        let plan = plan_transfer("a", &[0, 255], Density::Safe3px).unwrap();
        let draw = |name: &str| {
            let img = render_split_frame(name, "[SESS]", &plan, 0, 2, true, Density::Safe3px);
            img.to_rgb8().unwrap()
        };
        let (short, long) = (draw("a"), draw(&name));
        let margin = short.width() as usize - 6;
        for (y, (a, b)) in short
            .as_slice()
            .chunks(short.width() as usize)
            .zip(long.as_slice().chunks(long.width() as usize))
            .enumerate()
        {
            assert_eq!(a[margin..], b[margin..], "row {y}");
        }

        let long_folder = format!("sessions/{}/{name}", "ops-2026_".repeat(9));
        let screen = browser(&[(&name, 5000), (&long_folder, 5000)]);
        let rows = screen.rows();
        assert_eq!(rows.len(), 3);
        for row in rows {
            let width = i32::from(ROW.text_width(&row.label));
            assert!(width <= i32::from(flipper_ui::PANEL_W) - 16, "{}: {width}", row.label);
        }
    }

    /// The browser with these files, by their path and size.
    fn browser(files: &[(&str, u64)]) -> QrFerryScreen {
        let mut screen = QrFerryScreen::open();
        screen.vault_locked = false;
        screen.take_notice();
        let entries = files.iter().map(|(path, size)| FerryFileEntry {
            path: PathBuf::from("/nonexistent").join(path),
            rel_display: path.to_string(),
            file_name: path.rsplit('/').next().unwrap().into(),
            size: *size,
            oversized: *size > MAX_FERRY_BYTES as u64,
            active_session_item: false,
            is_note: false,
            in_ram: false,
            modified_unix: 0,
        });
        screen.entries = entries.collect();
        screen.selected = 0;
        screen
    }

    #[test]
    fn a_file_that_is_too_large_says_so_also_at_the_end_of_the_list() {
        use flipper_ui::FlipperKey;
        let names: Vec<String> = (1..=12).map(|i| format!("radio/{i:02}.sub")).collect();
        let mut files: Vec<(&str, u64)> = names.iter().map(|n| (n.as_str(), 100)).collect();
        files[11].1 = 18432;
        let mut screen = browser(&files);
        assert_eq!(screen.selected_row(), 1);
        screen.handle_key(FlipperKey::Up);
        assert_eq!(screen.selected_row(), 12);
        let rows = screen.rows().len();
        screen.handle_key(FlipperKey::Ok);
        assert!(screen.export_image().is_none());
        assert_eq!((screen.rows().len(), screen.selected_row()), (rows, 12), "no row moves");
        let why = screen.take_notice().expect("a reason");
        assert_eq!(why, "12.sub\nhas 18.0 KB. The limit is 4 KB.");
        assert_eq!(screen.take_notice(), None, "said once");
        screen.handle_key(FlipperKey::Up);
        screen.handle_key(FlipperKey::Ok);
        assert!(screen.take_notice().expect("a reason").starts_with("Read error"));
    }

    #[test]
    fn files_with_one_name_show_their_session() {
        let screen = browser(&[
            ("sessions/ops-20261222-1643/REPORT.md", 900),
            ("sessions/ops-20261223-0911/REPORT.md", 900),
            ("sessions/ops-20261223-0911/artifacts/notes/a.md", 40),
            ("notes/a.md", 40),
            ("radio/one.sub", 100),
        ]);
        let labels: Vec<String> = screen.rows()[1..].iter().map(|r| r.label.to_string()).collect();
        assert_eq!(
            labels,
            [
                "ops-20261222-1643/REPORT.md (900 B)",
                "ops-20261223-0911/REPORT.md (900 B)",
                "ops-20261223-0911/notes/a.md (40 B)",
                "notes/a.md (40 B)",
                "one.sub (100 B)",
            ]
        );
        let cut = shown_name(Some("ops-20261223-0911"), "REPORT.md", 100);
        assert!(cut.starts_with("..") && cut.ends_with("0911/REPORT.md"), "{cut}");
    }

    #[test]
    fn arrows_up_and_down_leave_a_running_code_alone() {
        use flipper_ui::FlipperKey;
        let mut screen = browser(&[]);
        let data: Vec<u8> = (0..1500u32).map(|i| (i * 7 % 251) as u8).collect();
        screen.start_export_bytes("a.bin", "captures", data.clone()).unwrap();
        let state = |screen: &QrFerryScreen| {
            let export = screen.export.borrow();
            let ex = export.as_ref().unwrap();
            (screen.fps, screen.density, ex.frame_idx, ex.playing)
        };
        screen.handle_key(FlipperKey::Right);
        let before = state(&screen);
        assert_eq!((before.2, before.3), (1, false));
        for key in [FlipperKey::Up, FlipperKey::Down] {
            screen.handle_key(key);
            assert_eq!(state(&screen), before, "{key:?}");
        }
        screen.handle_key(FlipperKey::View);
        assert_eq!(screen.fps, 4);
        screen.handle_key(FlipperKey::Edit);
        let now = state(&screen);
        assert!(now.1 != before.1 && !now.3, "a new size does not start a paused code");
        // The next file has the same speed.
        screen.handle_key(FlipperKey::Escape);
        screen.start_export_bytes("b.bin", "captures", data).unwrap();
        assert_eq!(screen.fps, 4);
    }

    #[test]
    fn vertical_170px_bounding_and_4_module_quiet_zone_assertions() {
        let data: Vec<u8> = (0..MAX_FERRY_BYTES).map(|i| ((i * 19 + 0x91) & 0xFF) as u8).collect();
        for density in [Density::Safe3px, Density::Dense2px] {
            let plan = plan_transfer("capture.bin", &data, density).unwrap();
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
            let plan = plan_transfer("capture.bin", &data, Density::Dense2px).unwrap();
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

    #[test]
    fn locked_vault_browses_ram_loot_and_unlocked_merges_unadopted_loot() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ENV_LOCK.lock().unwrap();

        let root = tmp_dir("locked-loot");
        let caps = root.join("captures");
        let loot = root.join("cz-loot");
        let hub_path = root.join("cz-targets.json");
        fs::create_dir_all(caps.join("cz-nfc")).unwrap();
        fs::create_dir_all(loot.join("cz-nfc")).unwrap();
        fs::create_dir_all(loot.join("cz-radio")).unwrap();

        fs::write(caps.join("cz-nfc/persisted.nfc"), b"Filetype: Flipper NFC device\n").unwrap();
        fs::write(loot.join("cz-nfc/staged.nfc"), b"Filetype: Flipper NFC device\n").unwrap();
        fs::write(loot.join("cz-radio/.half.tmp.123"), b"partial").unwrap();

        std::env::set_var("CZ_MOCK_VAULT", "locked");
        let (locked_list, is_locked) =
            discover_ferry_with_loot(&caps, &loot, &hub_path, false).unwrap();
        assert!(is_locked);
        assert_eq!(locked_list.len(), 1);
        assert!(locked_list[0].in_ram);
        assert_eq!(locked_list[0].file_name, "staged.nfc");

        std::env::set_var("CZ_MOCK_VAULT", "open");
        let (open_list, is_locked) =
            discover_ferry_with_loot(&caps, &loot, &hub_path, false).unwrap();
        assert!(!is_locked);
        assert_eq!(open_list.len(), 2);
        assert!(open_list[0].in_ram && open_list[0].file_name == "staged.nfc");
        assert!(!open_list[1].in_ram && open_list[1].file_name == "persisted.nfc");

        std::env::remove_var("CZ_MOCK_VAULT");
        fs::remove_dir_all(root).unwrap();
    }
}
