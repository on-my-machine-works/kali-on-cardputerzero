//! Byte-mode QR codes and `qrs`-compatible frames for in-app payload popups.

use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};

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

/// Keep byte mode and the requested ECC even when a higher level would fit.
/// The popup caps versions at 9 to preserve two pixels per module and the quiet zone.
pub fn encode_qr(data: &[u8], ecc: QrEcc, max_version: u8) -> Option<QrMatrix> {
    // Version 40-L's byte limit. Bound the segment allocation before encoding.
    if data.len() > 2953 {
        return None;
    }
    let level = match ecc {
        QrEcc::Medium => QrCodeEcc::Medium,
        QrEcc::Low => QrCodeEcc::Low,
    };
    let max = Version::new(max_version.clamp(1, Version::MAX.value()));
    let qr = QrCode::encode_segments_advanced(
        &[QrSegment::make_bytes(data)],
        level,
        Version::MIN,
        max,
        None,
        false,
    )
    .ok()?;
    let size = qr.size() as usize;
    let mut modules = Vec::with_capacity(size * size);
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            modules.push(qr.get_module(x, y));
        }
    }
    Some(QrMatrix { version: qr.version().value(), size, modules })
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
    let (total_frames, mode_str) = if std::str::from_utf8(payload).is_ok() && !payload.is_empty() {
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
    let hint = if total_frames > 1 { "L/R step frames" } else { "Scan with phone" };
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
    fn larger_codes_respect_version_and_byte_limits() {
        assert!(encode_qr(&[0; 231], QrEcc::Low, 9).is_none());
        let m = encode_qr(&[0; 231], QrEcc::Low, 10).unwrap();
        assert_eq!((m.version, m.size), (10, 57));
        assert_eq!(encode_qr(&[0; 2953], QrEcc::Low, 255).unwrap().version, 40);
        assert!(encode_qr(&[0; 2954], QrEcc::Low, 40).is_none());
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
        let synth =
            |n: usize| -> Vec<u8> { (0..n).map(|k| ((k * 37 + 0x21) % 95 + 0x20) as u8).collect() };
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
