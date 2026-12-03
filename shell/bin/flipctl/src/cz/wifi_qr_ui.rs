//! IMX219 camera Wi-Fi QR viewfinder IPC (`cz-qr-scan` seqlock preview) and
//! integer-scaled QR code rendering for `Share Wi-Fi QR`.

use flipper_ui::wifi::{parse_wifi_qr, WifiQr};

const PREVIEW_MAGIC: u32 = 0x5A32_5A50;
const PREVIEW_W: u32 = 160;
const PREVIEW_H: u32 = 120;
const PREVIEW_LEN: usize = (PREVIEW_W * PREVIEW_H) as usize;
const PREVIEW_HDR_LEN: usize = 16;

pub struct QrScanner {
    rx: std::sync::mpsc::Receiver<Result<Option<WifiQr>, String>>,
    preview_path: std::path::PathBuf,
    cancel_path: std::path::PathBuf,
    finished: bool,
    seq: u32,
}

impl QrScanner {
    pub fn spawn() -> Self {
        let rt_dir = flipper_ui::xdg::czctl_runtime_dir();
        let preview_path = rt_dir.join("cz_wifi_qr.shm");
        let cancel_path = rt_dir.join("cz_wifi_qr_cancel");
        let _ = std::fs::remove_file(&preview_path);
        let _ = std::fs::remove_file(&cancel_path);

        let (tx, rx) = std::sync::mpsc::channel();
        let prev_arg = preview_path.clone();
        let canc_arg = cancel_path.clone();
        std::thread::Builder::new()
            .name("wifi-qr-scan".into())
            .spawn(move || {
                let bin = ["/usr/bin/cz-qr-scan", "/usr/lib/cz-kali/cz-qr-scan"]
                    .into_iter()
                    .find(|p| std::path::Path::new(p).is_file())
                    .unwrap_or("cz-qr-scan");

                let mut cmd = std::process::Command::new(bin);
                cmd.args([
                    "--scan",
                    "14.0",
                    "--preview",
                    &prev_arg.to_string_lossy(),
                    "--cancel",
                    &canc_arg.to_string_lossy(),
                    "--wifi-only",
                ]);
                cmd.stdin(std::process::Stdio::null());
                let res = match cmd.output() {
                    Ok(out) => match out.status.code() {
                        Some(0) => {
                            let stdout = String::from_utf8_lossy(&out.stdout);
                            let parsed = stdout.lines().find_map(|ln| {
                                let (_, data) = ln.split_once('\t')?;
                                parse_wifi_qr(data.trim())
                            });
                            match parsed {
                                Some(qr) => Ok(Some(qr)),
                                None => Err("Not a Wi-Fi QR code".into()),
                            }
                        }
                        Some(4) | Some(130) => Ok(None),
                        _ => {
                            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                            Err(if err.is_empty() {
                                "Camera QR scan failed".into()
                            } else {
                                err
                            })
                        }
                    },
                    Err(e) => Err(format!("cz-qr-scan: {e}")),
                };
                let _ = tx.send(res);
            })
            .ok();

        Self {
            rx,
            preview_path,
            cancel_path,
            finished: false,
            seq: 0,
        }
    }

    pub fn poll_frame(&mut self) -> Option<slint::Image> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(&self.preview_path).ok()?;
        let mut hdr1 = [0u8; PREVIEW_HDR_LEN];
        file.read_exact(&mut hdr1).ok()?;
        let magic = u32::from_le_bytes([hdr1[0], hdr1[1], hdr1[2], hdr1[3]]);
        let seq1 = u32::from_le_bytes([hdr1[4], hdr1[5], hdr1[6], hdr1[7]]);
        let w = u16::from_le_bytes([hdr1[8], hdr1[9]]);
        let h = u16::from_le_bytes([hdr1[10], hdr1[11]]);
        if magic != PREVIEW_MAGIC
            || u32::from(w) != PREVIEW_W
            || u32::from(h) != PREVIEW_H
            || (seq1 & 1) != 0
            || seq1 == 0
            || seq1 == self.seq
        {
            return None;
        }
        let mut gray = vec![0u8; PREVIEW_LEN];
        file.read_exact(&mut gray).ok()?;
        file.seek(SeekFrom::Start(0)).ok()?;
        let mut hdr2 = [0u8; PREVIEW_HDR_LEN];
        file.read_exact(&mut hdr2).ok()?;
        let seq2 = u32::from_le_bytes([hdr2[4], hdr2[5], hdr2[6], hdr2[7]]);
        if seq2 != seq1 {
            return None;
        }
        self.seq = seq1;

        let theme = flipper_ui::theme_choice::current();
        let pal = theme.palette();
        let is_og = theme == flipper_ui::theme_choice::ThemeChoice::OgFlipper;
        let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(PREVIEW_W, PREVIEW_H);
        for (px, &g) in buffer.make_mut_slice().iter_mut().zip(gray.iter()) {
            if is_og {
                let gv = u32::from(g);
                *px = slint::Rgb8Pixel {
                    r: ((gv * u32::from(pal.white.0)) / 255) as u8,
                    g: ((gv * u32::from(pal.white.1)) / 255) as u8,
                    b: ((gv * u32::from(pal.white.2)) / 255) as u8,
                };
            } else {
                *px = slint::Rgb8Pixel { r: g, g, b: g };
            }
        }
        Some(slint::Image::from_rgb8(buffer))
    }

    pub fn try_finish(&mut self) -> Option<Result<Option<WifiQr>, String>> {
        match self.rx.try_recv() {
            Ok(res) => {
                self.finished = true;
                Some(res)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.finished = true;
                Some(Ok(None))
            }
        }
    }
}

impl Drop for QrScanner {
    fn drop(&mut self) {
        if !self.finished {
            let _ = std::fs::write(&self.cancel_path, b"1");
        }
    }
}

pub struct QrScan {
    pub scanner: Option<QrScanner>,
    pub frame: Option<slint::Image>,
    pub joining_ssid: Option<String>,
    pub error: Option<String>,
}

impl QrScan {
    pub fn open() -> Self {
        Self {
            scanner: Some(QrScanner::spawn()),
            frame: None,
            joining_ssid: None,
            error: None,
        }
    }
}

pub struct ShareQr {
    pub ssid: String,
    pub open_net: bool,
    pub hidden: bool,
    pub image: slint::Image,
    pub back_name: String,
    pub back_title: String,
    pub back_active: bool,
    pub back_selected: i32,
    pub back_scroll: i32,
}

/// Crisp integer-scaled dark-on-light QR code image for universal phone/Cardputer scanning.
pub fn share_qr_image(payload: &str) -> Option<slint::Image> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let code = QrCode::encode_text(payload, QrCodeEcc::Medium).ok()?;
    let n = code.size() as u32;
    let quiet = 2u32;
    let padded = n + 2 * quiet;
    let max_px = flipper_ui::theme::metric::WIFI_QR_VIEW_H as u32;
    let scale = (max_px / padded).clamp(1, 3);
    let out_sz = padded * scale;

    let (c0, c1) = flipper_ui::theme_choice::ground_and_ink();
    let luma = |(r, g, b): (u8, u8, u8)| -> u32 {
        77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)
    };
    let (rgb0, rgb1) = (c0.to_rgb8(), c1.to_rgb8());
    let (light, dark) = if luma(rgb0) >= luma(rgb1) { (rgb0, rgb1) } else { (rgb1, rgb0) };

    let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(out_sz, out_sz);
    for (idx, px) in buffer.make_mut_slice().iter_mut().enumerate() {
        let ox = (idx as u32 % out_sz) / scale;
        let oy = (idx as u32 / out_sz) / scale;
        let is_dark = if ox >= quiet && oy >= quiet && ox < quiet + n && oy < quiet + n {
            code.get_module((ox - quiet) as i32, (oy - quiet) as i32)
        } else {
            false
        };
        let (r, g, b) = if is_dark { dark } else { light };
        *px = slint::Rgb8Pixel { r, g, b };
    }
    Some(slint::Image::from_rgb8(buffer))
}
