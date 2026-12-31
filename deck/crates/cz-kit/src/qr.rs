//! Compact ISO/IEC 18004 QR Code encoder (Byte mode, Versions 1..=9, ECC M/L)
//! and `qrs`-compatible multi-frame chunker for 320x170 in-app payload popups.

use crate::model::{Kv, Tone};
use crate::screen::QrView;

pub const MAX_QR_BYTES: usize = 4096;
pub const IN_APP_CANVAS_PX: u32 = 124;
pub const QUIET_MODULES: u32 = 4;
const QRS_HEADER_BYTES: usize = 20;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum QrEcc {
    Medium,
    Low,
}

impl QrEcc {
    const fn format_bits(self) -> u32 {
        match self {
            Self::Low => 0b01,
            Self::Medium => 0b00,
        }
    }
}

#[derive(Copy, Clone)]
struct VerSpec {
    total_cw: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
}

impl VerSpec {
    const fn data_cw(self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }
}

const SPECS_LOW: [VerSpec; 9] = [
    VerSpec { total_cw: 26, ec_per_block: 7, g1_blocks: 1, g1_data: 19, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 44, ec_per_block: 10, g1_blocks: 1, g1_data: 34, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 70, ec_per_block: 15, g1_blocks: 1, g1_data: 55, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 100, ec_per_block: 20, g1_blocks: 1, g1_data: 80, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 134, ec_per_block: 26, g1_blocks: 1, g1_data: 108, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 172, ec_per_block: 18, g1_blocks: 2, g1_data: 68, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 196, ec_per_block: 20, g1_blocks: 2, g1_data: 78, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 242, ec_per_block: 24, g1_blocks: 2, g1_data: 97, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 292, ec_per_block: 30, g1_blocks: 2, g1_data: 116, g2_blocks: 0, g2_data: 0 },
];

const SPECS_MED: [VerSpec; 9] = [
    VerSpec { total_cw: 26, ec_per_block: 10, g1_blocks: 1, g1_data: 16, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 44, ec_per_block: 16, g1_blocks: 1, g1_data: 28, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 70, ec_per_block: 26, g1_blocks: 1, g1_data: 44, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 100, ec_per_block: 18, g1_blocks: 2, g1_data: 32, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 134, ec_per_block: 24, g1_blocks: 2, g1_data: 43, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 172, ec_per_block: 16, g1_blocks: 4, g1_data: 27, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 196, ec_per_block: 18, g1_blocks: 4, g1_data: 31, g2_blocks: 0, g2_data: 0 },
    VerSpec { total_cw: 242, ec_per_block: 22, g1_blocks: 2, g1_data: 38, g2_blocks: 2, g2_data: 39 },
    VerSpec { total_cw: 292, ec_per_block: 22, g1_blocks: 3, g1_data: 36, g2_blocks: 2, g2_data: 37 },
];

fn align_centers(version: u8) -> &'static [usize] {
    match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        _ => &[],
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    p
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen.len()];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.copy_within(1.., 0);
        rem[gen.len() - 1] = 0;
        for (r, &g) in rem.iter_mut().zip(gen.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x]
    }
}

fn push_bits(out: &mut Vec<u8>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) as u8);
    }
}

fn build_codewords(data: &[u8], spec: VerSpec) -> Vec<u8> {
    let cap_bits = spec.data_cw() * 8;
    let mut bits = Vec::with_capacity(cap_bits);
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, 8);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    let term = 4.min(cap_bits.saturating_sub(bits.len()));
    push_bits(&mut bits, 0, term);
    while !bits.len().is_multiple_of(8) {
        bits.push(0);
    }
    let mut data_cw = Vec::with_capacity(spec.data_cw());
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &b in chunk {
            byte = (byte << 1) | b;
        }
        data_cw.push(byte);
    }
    for &pad in [0xECu8, 0x11].iter().cycle() {
        if data_cw.len() >= spec.data_cw() {
            break;
        }
        data_cw.push(pad);
    }

    let gen = rs_generator(spec.ec_per_block);
    let total_blocks = spec.g1_blocks + spec.g2_blocks;
    let mut data_blocks = Vec::with_capacity(total_blocks);
    let mut ec_blocks = Vec::with_capacity(total_blocks);
    let mut pos = 0usize;
    for i in 0..total_blocks {
        let len = if i < spec.g1_blocks { spec.g1_data } else { spec.g2_data };
        let blk = &data_cw[pos..pos + len];
        pos += len;
        ec_blocks.push(rs_remainder(blk, &gen));
        data_blocks.push(blk);
    }

    let max_data = spec.g1_data.max(spec.g2_data);
    let mut out = Vec::with_capacity(spec.total_cw);
    for col in 0..max_data {
        for blk in &data_blocks {
            if let Some(&b) = blk.get(col) {
                out.push(b);
            }
        }
    }
    for col in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            out.push(ec[col]);
        }
    }
    debug_assert_eq!(out.len(), spec.total_cw);
    out
}

fn format_info_bits(ecc: QrEcc, mask: u8) -> u32 {
    let data = (ecc.format_bits() << 3) | u32::from(mask & 7);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ (((rem >> 9) & 1) * 0x537);
    }
    ((data << 10) | (rem & 0x3FF)) ^ 0x5412
}

fn version_info_bits(version: u8) -> u32 {
    let mut rem = u32::from(version);
    for _ in 0..12 {
        rem = (rem << 1) ^ (((rem >> 11) & 1) * 0x1F25);
    }
    (u32::from(version) << 12) | (rem & 0xFFF)
}

fn draw_format(modules: &mut [bool], is_fn: &mut [bool], size: usize, ecc: QrEcc, mask: u8) {
    let bits = format_info_bits(ecc, mask);
    let mut set = |x: usize, y: usize, dark: bool| {
        modules[y * size + x] = dark;
        is_fn[y * size + x] = true;
    };
    for i in 0..15 {
        let dark = ((bits >> i) & 1) != 0;
        if i < 6 {
            set(8, i, dark);
        } else if i < 8 {
            set(8, i + 1, dark);
        } else if i == 8 {
            set(7, 8, dark);
        } else {
            set(14 - i, 8, dark);
        }
        if i < 8 {
            set(size - 1 - i, 8, dark);
        } else {
            set(8, size - 15 + i, dark);
        }
    }
    set(8, size - 8, true);
}

fn mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (y / 2 + x / 3).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

fn penalty_score(m: &[bool], size: usize) -> i32 {
    const PAT_A: [bool; 11] =
        [false, false, false, false, true, false, true, true, true, false, true];
    const PAT_B: [bool; 11] =
        [true, false, true, true, true, false, true, false, false, false, false];
    let get = |x: usize, y: usize| m[y * size + x];
    let mut score = 0i32;
    let mut padded = Vec::with_capacity(size + 8);

    for idx in 0..size {
        for horiz in [true, false] {
            let mut run_color = false;
            let mut run_len = 0usize;
            padded.clear();
            padded.extend_from_slice(&[false; 4]);
            for pos in 0..size {
                let c = if horiz { get(pos, idx) } else { get(idx, pos) };
                padded.push(c);
                if pos == 0 {
                    run_color = c;
                    run_len = 1;
                } else if c == run_color {
                    run_len += 1;
                    if run_len == 5 {
                        score += 3;
                    } else if run_len > 5 {
                        score += 1;
                    }
                } else {
                    run_color = c;
                    run_len = 1;
                }
            }
            padded.extend_from_slice(&[false; 4]);
            for win in padded.windows(11) {
                if win == PAT_A {
                    score += 40;
                }
                if win == PAT_B {
                    score += 40;
                }
            }
        }
    }

    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = get(x, y);
            if c == get(x + 1, y) && c == get(x, y + 1) && c == get(x + 1, y + 1) {
                score += 3;
            }
        }
    }

    let dark = m.iter().filter(|&&b| b).count() as i32;
    let total = (size * size) as i32;
    let k = ((dark * 20 - total * 10).abs() + total - 1) / total - 1;
    score + k.max(0) * 10
}

pub fn encode_qr(data: &[u8], ecc: QrEcc, max_version: u8) -> Option<QrMatrix> {
    let max_v = usize::from(max_version.clamp(1, 9));
    let table = match ecc {
        QrEcc::Low => &SPECS_LOW[..max_v],
        QrEcc::Medium => &SPECS_MED[..max_v],
    };
    // Byte mode needs 4 (mode) + 8 (len) bits = 1.5 bytes overhead.
    let (v_idx, &spec) = table
        .iter()
        .enumerate()
        .find(|(_, s)| data.len() * 8 + 12 <= s.data_cw() * 8)?;
    let version = (v_idx + 1) as u8;
    let size = 17 + 4 * usize::from(version);
    let mut base = vec![false; size * size];
    let mut is_fn = vec![false; size * size];

    let mut set_fn = |x: i32, y: i32, dark: bool| {
        if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
            let idx = y as usize * size + x as usize;
            base[idx] = dark;
            is_fn[idx] = true;
        }
    };

    // Finder patterns + 1-module white separators.
    for (fx, fy) in [(0i32, 0i32), (size as i32 - 7, 0), (0, size as i32 - 7)] {
        for dy in -1..=7 {
            for dx in -1..=7 {
                let dark = (0..=6).contains(&dx)
                    && (0..=6).contains(&dy)
                    && (dx == 0 || dx == 6 || dy == 0 || dy == 6 || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                set_fn(fx + dx, fy + dy, dark);
            }
        }
    }

    for i in 8..size - 8 {
        let dark = i.is_multiple_of(2);
        set_fn(i as i32, 6, dark);
        set_fn(6, i as i32, dark);
    }

    let centers = align_centers(version);
    let last = centers.len().saturating_sub(1);
    for (iy, &cy) in centers.iter().enumerate() {
        for (ix, &cx) in centers.iter().enumerate() {
            if (ix == 0 && (iy == 0 || iy == last)) || (iy == 0 && ix == last) {
                continue;
            }
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let dist = dx.abs().max(dy.abs());
                    set_fn(cx as i32 + dx, cy as i32 + dy, dist != 1);
                }
            }
        }
    }

    // Reserve format areas + dark module; draw version info if V >= 7.
    if version >= 7 {
        let vbits = version_info_bits(version);
        for i in 0..18 {
            let dark = ((vbits >> i) & 1) != 0;
            let a = (size - 11 + (i % 3)) as i32;
            let b = (i / 3) as i32;
            set_fn(a, b, dark);
            set_fn(b, a, dark);
        }
    }
    draw_format(&mut base, &mut is_fn, size, ecc, 0);

    let codewords = build_codewords(data, spec);
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut x = size as i32 - 1;
    let mut upward = true;
    while x >= 1 {
        if x == 6 {
            x -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in [0i32, 1] {
                let cx = (x - dx) as usize;
                let idx = y * size + cx;
                if !is_fn[idx] {
                    let dark = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    base[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        x -= 2;
    }

    let mut best_modules = base.clone();
    let mut best_score = i32::MAX;
    for mask in 0..8u8 {
        let mut cand = base.clone();
        let mut fn_copy = is_fn.clone();
        for y in 0..size {
            for cx in 0..size {
                let idx = y * size + cx;
                if !fn_copy[idx] && mask_bit(mask, cx, y) {
                    cand[idx] = !cand[idx];
                }
            }
        }
        draw_format(&mut cand, &mut fn_copy, size, ecc, mask);
        let sc = penalty_score(&cand, size);
        if sc < best_score {
            best_score = sc;
            best_modules = cand;
        }
    }

    Some(QrMatrix { version, size, modules: best_modules })
}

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

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(B64[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64[(n & 0x3F) as usize] as char);
        i += 3;
    }
    match data.len() - i {
        1 => {
            let n = (data[i] as u32) << 16;
            out.push(B64[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
            out.push(B64[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn qrs_frames(file_name: &str, data: &[u8]) -> Vec<String> {
    let mut safe_name = String::new();
    for unit in file_name.encode_utf16() {
        match u8::try_from(unit).ok().map(char::from) {
            Some(c) if (c == ' ' || c.is_ascii_graphic()) && c != '"' && c != '\\' => {
                safe_name.push(c)
            }
            _ => safe_name.push_str(&format!("\\u{unit:04x}")),
        }
    }
    let meta = format!("{{\"filename\":\"{safe_name}\"}}");
    let mut file = Vec::with_capacity(8 + meta.len() + data.len());
    for part in [meta.as_bytes(), data] {
        file.extend((part.len() as u32).to_be_bytes());
        file.extend(part);
    }
    // 20-byte qrs header + 112-byte chunk = 132 bytes -> 176 Base64 chars (fits Version 8/9 at 2px).
    let part_bytes = 112usize;
    let total = file.len().div_ceil(part_bytes).max(1) as u32;
    let checksum = crc32(&file) ^ total;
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

fn encode_fitting_canvas(payload: &[u8]) -> Option<(QrMatrix, u32)> {
    for ecc in [QrEcc::Medium, QrEcc::Low] {
        if let Some(m) = encode_qr(payload, ecc, 9) {
            let span = m.size as u32 + 2 * QUIET_MODULES;
            let scale = IN_APP_CANVAS_PX / span;
            if scale >= 2 {
                return Some((m, scale));
            }
        }
    }
    None
}

fn escape_wifi_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub fn format_wifi_qr(ssid: &str, auth: &str, key: &str) -> String {
    let auth_upper = auth.to_ascii_uppercase();
    let t = if key.is_empty() || auth_upper.contains("OPEN") || auth_upper == "NOPASS" {
        "nopass"
    } else if auth_upper.contains("WEP") {
        "WEP"
    } else {
        "WPA"
    };
    let s = escape_wifi_field(ssid);
    if t == "nopass" {
        format!("WIFI:S:{s};T:nopass;;")
    } else {
        let p = escape_wifi_field(key);
        format!("WIFI:S:{s};T:{t};P:{p};;")
    }
}

pub fn build_qr_view(
    heading: impl Into<String>,
    kind_label: &str,
    file_name: impl Into<String>,
    payload: &[u8],
    frame_idx: usize,
    preview: &str,
) -> Result<(QrView, usize), String> {
    if payload.is_empty() {
        return Err("Empty QR payload".into());
    }
    if payload.len() > MAX_QR_BYTES {
        return Err(format!("Over 4 KB ({} B)", payload.len()));
    }
    let file_name = file_name.into();
    let (total_frames, mode_str) =
        if std::str::from_utf8(payload).is_ok() && !payload.is_empty() {
            if let Some((m, scale)) = encode_fitting_canvas(payload) {
                (1usize, format!("RAW V{} ({scale}px)", m.version))
            } else {
                let n = qrs_frames(&file_name, payload).len();
                (n, format!("QRS {}/{n} (2px)", (frame_idx % n) + 1))
            }
        } else {
            let n = qrs_frames(&file_name, payload).len();
            (n, format!("QRS {}/{n} (2px)", (frame_idx % n) + 1))
        };

    let idx = frame_idx % total_frames.max(1);
    let hint = if total_frames > 1 {
        "L/R step frames"
    } else {
        "Scan with phone"
    };
    let items = vec![
        Kv::new("Type", kind_label).tone(Tone::Accent),
        Kv::new("Mode", mode_str).tone(Tone::Ok),
        Kv::new("Size", format!("{} B ({:08x})", payload.len(), crc32(payload))),
        Kv::new("Data", crate::geometry::fit_px(preview, 132)),
        Kv::new("Hint", hint).tone(Tone::Dim),
    ];
    Ok((
        QrView {
            heading: heading.into(),
            items,
            payload: payload.to_vec(),
            file_name,
            frame_idx: idx,
        },
        total_frames,
    ))
}

pub fn render_view_image(view: &QrView) -> slint::Image {
    let white = slint::Rgb8Pixel { r: 255, g: 255, b: 255 };
    let black = slint::Rgb8Pixel { r: 0, g: 0, b: 0 };
    let mut buf =
        slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(IN_APP_CANVAS_PX, IN_APP_CANVAS_PX);
    let px = buf.make_mut_slice();
    px.fill(white);

    let matrix_and_scale = if std::str::from_utf8(&view.payload).is_ok() {
        encode_fitting_canvas(&view.payload)
    } else {
        None
    }
    .or_else(|| {
        let frames = qrs_frames(&view.file_name, &view.payload);
        let code = frames.get(view.frame_idx % frames.len().max(1))?;
        encode_fitting_canvas(code.as_bytes())
    });

    if let Some((matrix, scale)) = matrix_and_scale {
        let qr_px = matrix.size as u32 * scale;
        let inset = (IN_APP_CANVAS_PX - qr_px) / 2;
        for my in 0..matrix.size {
            for mx in 0..matrix.size {
                if matrix.get(mx, my) {
                    let x0 = inset + mx as u32 * scale;
                    let y0 = inset + my as u32 * scale;
                    for dy in 0..scale {
                        let row = ((y0 + dy) * IN_APP_CANVAS_PX) as usize;
                        for dx in 0..scale {
                            px[row + (x0 + dx) as usize] = black;
                        }
                    }
                }
            }
        }
    }
    slint::Image::from_rgb8(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_qr_escapes_special_characters_and_handles_open_networks() {
        assert_eq!(
            format_wifi_qr("Corp;Lab:5G", "WPA2-PSK", "s3cr3t,key\\1"),
            r"WIFI:S:Corp\;Lab\:5G;T:WPA;P:s3cr3t\,key\\1;;"
        );
        assert_eq!(format_wifi_qr("GuestNet", "Open", ""), "WIFI:S:GuestNet;T:nopass;;");
        assert_eq!(format_wifi_qr("Legacy", "WEP", "12345"), "WIFI:S:Legacy;T:WEP;P:12345;;");
    }

    #[test]
    fn format_and_version_bch_match_iso18004_tables() {
        // ISO/IEC 18004 Annex C Table C.1 & D.1 standard vectors.
        assert_eq!(format_info_bits(QrEcc::Medium, 0), 0x5412);
        assert_eq!(format_info_bits(QrEcc::Medium, 2), 0x5E7C);
        assert_eq!(format_info_bits(QrEcc::Low, 0), 0x77C4);
        assert_eq!(format_info_bits(QrEcc::Low, 4), 0x662F);
        assert_eq!(version_info_bits(7), 0x07C94);
        assert_eq!(version_info_bits(8), 0x085BC);
        assert_eq!(version_info_bits(9), 0x09A99);
    }

    #[test]
    fn matches_nayuki_qrcodegen_bit_for_bit_across_v1_through_v9() {
        fn bits_crc(bits: &[bool]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in bits {
                c ^= u32::from(b);
                for _ in 0..8 {
                    let m = (c & 1).wrapping_neg();
                    c = (c >> 1) ^ (0xEDB8_8320 & m);
                }
            }
            !c
        }
        let synth = |n: usize| -> Vec<u8> {
            (0..n).map(|k| ((k * 37 + 0x21) % 95 + 0x20) as u8).collect()
        };
        let vectors: &[(Vec<u8>, QrEcc, u8, u32)] = &[
            (b"https://kali.org".to_vec(), QrEcc::Medium, 2, 0x9D4F_43B5),
            (b"https://kali.org".to_vec(), QrEcc::Low, 1, 0x4152_B374),
            (b"WIFI:S:CorpLab;T:WPA;P:s3cr3tKey123;;".to_vec(), QrEcc::Medium, 3, 0x083C_B6D6),
            (b"WIFI:S:CorpLab;T:WPA;P:s3cr3tKey123;;".to_vec(), QrEcc::Low, 3, 0x2EAD_C139),
            (b"rtltcp://10.55.0.1:1234".to_vec(), QrEcc::Medium, 2, 0xEC65_9267),
            (b"rtltcp://10.55.0.1:1234".to_vec(), QrEcc::Low, 2, 0x8B96_5C4B),
            (synth(50), QrEcc::Medium, 4, 0x6622_2AA3),
            (synth(50), QrEcc::Low, 3, 0x971D_C3D7),
            (synth(85), QrEcc::Medium, 6, 0xDBCA_7EE3),
            (synth(85), QrEcc::Low, 5, 0xD82F_7CEF),
            (synth(120), QrEcc::Medium, 7, 0x06E6_C5C2),
            (synth(120), QrEcc::Low, 6, 0xBBAD_D8A7),
            (synth(155), QrEcc::Medium, 9, 0x50D5_8D8F),
            (synth(155), QrEcc::Low, 8, 0xD4C4_DF2F),
            (synth(190), QrEcc::Low, 8, 0x5257_02F0),
        ];
        for (data, ecc, want_ver, want_crc) in vectors {
            let m = encode_qr(data, *ecc, 9).unwrap();
            assert_eq!(m.version, *want_ver, "len={} ecc={ecc:?}", data.len());
            assert_eq!(bits_crc(&m.modules), *want_crc, "v={want_ver} ecc={ecc:?}");
        }
    }

    #[test]
    fn renders_bounded_124px_canvas_with_4_module_quiet_zone_and_qrs_fallback() {
        for payload in [
            &b"https://kali.org"[..],
            &b"rtltcp://10.55.0.1:1234"[..],
            &[b'A'; 190][..],
            &[0x91; 900][..],
        ] {
            let (view, frames) =
                build_qr_view("QR Test", "URI", "event.json", payload, 0, "preview").unwrap();
            if payload.len() <= 190 {
                assert_eq!(frames, 1);
            } else {
                assert!(frames > 1);
            }
            let img = render_view_image(&view).to_rgb8().unwrap();
            assert_eq!((img.width(), img.height()), (IN_APP_CANVAS_PX, IN_APP_CANVAS_PX));
            let quiet_px = QUIET_MODULES * 2;
            let mut dark = 0usize;
            for y in 0..IN_APP_CANVAS_PX {
                for x in 0..IN_APP_CANVAS_PX {
                    let p = img.as_slice()[(y * IN_APP_CANVAS_PX + x) as usize];
                    if p.r == 0 {
                        dark += 1;
                        assert!(
                            x >= quiet_px
                                && x < IN_APP_CANVAS_PX - quiet_px
                                && y >= quiet_px
                                && y < IN_APP_CANVAS_PX - quiet_px,
                            "quiet zone breached at ({x}, {y})"
                        );
                    }
                }
            }
            assert!(dark > 100);
        }
        assert!(build_qr_view("Big", "Raw", "big.bin", &[0; MAX_QR_BYTES + 1], 0, "").is_err());
    }
}
