//! Shared 30 FPS IMX219 camera QR scanner (`cz-qr-scan` seqlock preview),
//! generic `QrModal` controller, and integer-scaled QR code image encoder.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flipper_ui::FlipperKey;

const PREVIEW_MAGIC: u32 = 0x5A32_5A50;
const PREVIEW_W: u32 = 160;
const PREVIEW_H: u32 = 120;
const PREVIEW_LEN: usize = (PREVIEW_W * PREVIEW_H) as usize;
const PREVIEW_HDR_LEN: usize = 16;

/// Symbology / payload filter passed down to `cz-qr-scan` so 1D moiré barcodes
/// and unrelated QR codes are ignored in real time without stopping the camera.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum QrFilter {
    Any,
    WifiOnly,
    TunnelOnly,
}

impl QrFilter {
    pub const fn cli_flag(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::WifiOnly => Some("--wifi-only"),
            Self::TunnelOnly => Some("--tunnel-only"),
        }
    }

    const fn shm_stem(self) -> &'static str {
        match self {
            Self::Any => "cz_qr",
            Self::WifiOnly => "cz_wifi_qr",
            Self::TunnelOnly => "cz_tun_qr",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanOutcome<T = String> {
    Decoded(T),
    TimedOut,
    Cancelled,
}

/// Strip `cz-qr-scan`'s leading `<symbology>\t` tag from line 1 while preserving
/// multi-line QR payloads (such as WireGuard `[Interface]` / `[Peer]` configs).
pub fn extract_qr_payload(stdout: &str) -> Option<String> {
    let raw = stdout.strip_suffix('\n').unwrap_or(stdout);
    let first_line = raw.find('\n').map(|idx| &raw[..idx]).unwrap_or(raw);
    let payload = match first_line.find('\t') {
        Some(tab) => &raw[tab + 1..],
        None => raw,
    };
    (!payload.trim().is_empty()).then(|| payload.to_string())
}

// Only bytes 13 and 15 belong to the UI after the helper publishes the header.
const ZOOM_OFFSET: u64 = 13;
const ZOOM_2X: u8 = 2;
const EXTENSIONS_OFFSET: u64 = 15;
const EXTENSION: Duration = Duration::from_secs(10);

pub fn countdown(scanner: Option<&CameraQrScanner>) -> slint::SharedString {
    scanner.map(|s| format!("{}s remaining", s.seconds_left).into()).unwrap_or_default()
}

pub fn scan_buttons(
    scanner: Option<&CameraQrScanner>,
    retry: bool,
) -> slint::ModelRc<slint::SharedString> {
    if retry {
        return super::menus::labels(&["Back", "", "", "", "Retry"]);
    }
    let zoom = match scanner.and_then(|s| s.zoomed) {
        Some(false) => "Zoom 1x",
        Some(true) => "Zoom 2x",
        None => "",
    };
    let extend = if scanner.is_some_and(CameraQrScanner::can_extend) { "+10s" } else { "" };
    super::menus::labels(&["Cancel", "", zoom, "", extend])
}

fn poll_shm_frame(preview_path: &Path, last_seq: &mut u32) -> Option<(slint::Image, bool, u8)> {
    let mut file = std::fs::File::open(preview_path).ok()?;
    let mut hdr1 = [0u8; PREVIEW_HDR_LEN];
    // Read the sequence before any mutable payload fields (including RGB).
    // This reader uses separate file reads, not a shared mmap reference.
    file.read_exact(&mut hdr1[..8]).ok()?;
    let magic = u32::from_le_bytes([hdr1[0], hdr1[1], hdr1[2], hdr1[3]]);
    let seq1 = u32::from_le_bytes([hdr1[4], hdr1[5], hdr1[6], hdr1[7]]);
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    file.read_exact(&mut hdr1[8..]).ok()?;
    let w = u16::from_le_bytes([hdr1[8], hdr1[9]]);
    let h = u16::from_le_bytes([hdr1[10], hdr1[11]]);
    if magic != PREVIEW_MAGIC
        || u32::from(w) != PREVIEW_W
        || u32::from(h) != PREVIEW_H
        || (seq1 & 1) != 0
        || seq1 == 0
        || seq1 == *last_seq
    {
        return None;
    }
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(PREVIEW_W, PREVIEW_H);
    if hdr1[12] == 1 {
        file.read_exact(buffer.make_mut_bytes()).ok()?;
    } else {
        let mut gray = vec![0u8; PREVIEW_LEN];
        file.read_exact(&mut gray).ok()?;
        let theme = flipper_ui::theme_choice::current();
        let pal = theme.palette();
        let is_og = theme == flipper_ui::theme_choice::ThemeChoice::OgFlipper;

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
    }
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut hdr2 = [0u8; PREVIEW_HDR_LEN];
    file.read_exact(&mut hdr2).ok()?;
    let seq2 = u32::from_le_bytes([hdr2[4], hdr2[5], hdr2[6], hdr2[7]]);
    if seq2 != seq1 {
        return None;
    }
    *last_seq = seq1;

    Some((slint::Image::from_rgb8(buffer), hdr1[14] == 1, hdr1[EXTENSIONS_OFFSET as usize]))
}

/// Live IMX219 `cz-qr-scan` background worker with lock-free seqlock `160x120` preview.
pub struct CameraQrScanner {
    rx: Receiver<Result<ScanOutcome, String>>,
    preview_path: PathBuf,
    cancel_path: PathBuf,
    finished: bool,
    seq: u32,
    zoomed: Option<bool>,
    // Zero means unsupported. The helper starts at one and each press adds one.
    extensions: u8,
    deadline: Instant,
    seconds_left: u64,
}

impl CameraQrScanner {
    pub fn spawn(filter: QrFilter, timeout_secs: f32) -> Self {
        let rt_dir = flipper_ui::xdg::czctl_runtime_dir();
        let stem = filter.shm_stem();
        let preview_path = rt_dir.join(format!("{stem}.shm"));
        let cancel_path = rt_dir.join(format!("{stem}_cancel"));
        let _ = std::fs::remove_file(&preview_path);
        let _ = std::fs::remove_file(&cancel_path);

        let (tx, rx) = std::sync::mpsc::channel();
        let prev_arg = preview_path.clone();
        let canc_arg = cancel_path.clone();
        let timeout_secs = timeout_secs.max(1.0);
        let timeout_arg = format!("{timeout_secs:.1}");
        let deadline = Instant::now() + std::time::Duration::from_secs_f32(timeout_secs);
        std::thread::Builder::new()
            .name("cz-qr-scan".into())
            .spawn(move || {
                let bin = ["/usr/bin/cz-qr-scan", "/usr/lib/cz-kali/cz-qr-scan"]
                    .into_iter()
                    .find(|p| Path::new(p).is_file())
                    .unwrap_or("cz-qr-scan");

                let mut cmd = Command::new(bin);
                cmd.args([
                    "--scan",
                    &timeout_arg,
                    "--color",
                    "--preview",
                    &prev_arg.to_string_lossy(),
                    "--cancel",
                    &canc_arg.to_string_lossy(),
                ]);
                if let Some(flag) = filter.cli_flag() {
                    cmd.arg(flag);
                }
                cmd.stdin(Stdio::null());
                let res = match cmd.output() {
                    Ok(out) => match out.status.code() {
                        Some(0) => {
                            let stdout = String::from_utf8_lossy(&out.stdout);
                            match extract_qr_payload(&stdout) {
                                Some(payload) => Ok(ScanOutcome::Decoded(payload)),
                                None => Err("Empty QR payload".into()),
                            }
                        }
                        Some(4) => Ok(ScanOutcome::TimedOut),
                        Some(130) => Ok(ScanOutcome::Cancelled),
                        _ => {
                            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                            Err(if err.is_empty() { "Camera QR scan failed".into() } else { err })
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
            zoomed: None,
            extensions: 0,
            deadline,
            seconds_left: timeout_secs.ceil() as u64,
        }
    }

    // Keep ticking even if the camera misses frames. Only the helper's
    // exit code ends the scan, so a final decode can still succeed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let left = self.deadline.saturating_duration_since(now);
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
        let changed = self.seconds_left != seconds;
        self.seconds_left = seconds;
        changed
    }

    pub fn poll_frame(&mut self) -> Option<slint::Image> {
        let (frame, can_zoom, extensions) = poll_shm_frame(&self.preview_path, &mut self.seq)?;
        self.zoomed = can_zoom.then_some(self.zoomed.unwrap_or(false));
        self.extensions = extensions;
        Some(frame)
    }

    fn write_control(&self, offset: u64, value: u8) -> bool {
        use std::os::unix::fs::FileExt;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&self.preview_path)
            .and_then(|file| file.write_all_at(&[value], offset))
            .is_ok()
    }

    fn can_extend(&self) -> bool {
        self.extensions > 0 && self.extensions < u8::MAX
    }

    pub fn control_key(&mut self, key: FlipperKey) -> bool {
        if key == FlipperKey::Run {
            if !self.can_extend() || !self.write_control(EXTENSIONS_OFFSET, self.extensions + 1) {
                return false;
            }
            self.extensions += 1;
            self.deadline += EXTENSION;
            self.seconds_left += EXTENSION.as_secs();
            return true;
        }
        let Some(zoomed) = self.zoomed else { return false };
        let next = match key {
            FlipperKey::Left => false,
            FlipperKey::Right => true,
            FlipperKey::Power => !zoomed,
            _ => return false,
        };
        if next == zoomed {
            return false;
        }
        let value = if next { ZOOM_2X } else { 0 };
        if !self.write_control(ZOOM_OFFSET, value) {
            return false;
        }
        self.zoomed = Some(next);
        true
    }

    pub fn try_finish(&mut self) -> Option<Result<ScanOutcome, String>> {
        match self.rx.try_recv() {
            Ok(res) => {
                self.finished = true;
                Some(res)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.finished = true;
                Some(Ok(ScanOutcome::Cancelled))
            }
        }
    }
}

impl Drop for CameraQrScanner {
    fn drop(&mut self) {
        if !self.finished {
            let _ = std::fs::write(&self.cancel_path, b"1");
        }
    }
}

/// Caller-supplied labels for the shared `QrModal` UI.
#[derive(Clone, Debug)]
pub struct QrModalCopy {
    /// Header pill title (e.g. `"Scan Tunnel QR"`, `"Scan QR Code"`).
    pub tab: &'static str,
    /// Side-column title while aiming the camera.
    pub prompt_title: &'static str,
    /// Three helper lines shown above the countdown while aiming.
    pub prompt_lines: [String; 3],
    /// Side-column title while running the post-scan import handler.
    pub busy_title: &'static str,
    /// Two helper lines shown while running the post-scan import handler.
    pub busy_lines: [String; 2],
    /// Second line shown on scan timeout (e.g. `"WireGuard / Proxy"`).
    pub timeout_hint: &'static str,
}

pub enum KeyAction {
    Consumed,
    Redraw,
    Close,
}

pub enum SessionPoll {
    Unchanged,
    Redraw,
    Closed(Option<Import>),
}

pub enum Import {
    Message(Vec<String>),
    PublicKey { key: String, fingerprint: String },
}

type QrHandler = dyn Fn(String) -> Result<Import, String> + Send + Sync + 'static;

/// Generic interactive QR scan session driving `Root`'s `qr_modal_*` properties.
pub struct QrScanSession {
    filter: QrFilter,
    timeout_secs: f32,
    copy: QrModalCopy,
    handler: Option<Arc<QrHandler>>,
    scanner: Option<CameraQrScanner>,
    frame: Option<slint::Image>,
    processing: Option<Receiver<Result<Import, String>>>,
    error: Option<String>,
    timed_out: bool,
    spin_since: Instant,
    spin: i32,
}

impl QrScanSession {
    pub fn open<F>(filter: QrFilter, timeout_secs: f32, copy: QrModalCopy, handler: F) -> Self
    where
        F: Fn(String) -> Result<Import, String> + Send + Sync + 'static,
    {
        Self {
            filter,
            timeout_secs,
            copy,
            handler: Some(Arc::new(handler)),
            scanner: Some(CameraQrScanner::spawn(filter, timeout_secs)),
            frame: None,
            processing: None,
            error: None,
            timed_out: false,
            spin_since: Instant::now(),
            spin: 0,
        }
    }

    pub fn demo(copy: QrModalCopy) -> Self {
        Self {
            filter: QrFilter::Any,
            timeout_secs: 25.0,
            copy,
            handler: None,
            scanner: None,
            frame: None,
            processing: None,
            error: None,
            timed_out: false,
            spin_since: Instant::now(),
            spin: 0,
        }
    }

    pub fn is_camera_streaming(&self) -> bool {
        self.scanner.is_some()
    }

    pub fn on_key(&mut self, key: FlipperKey) -> KeyAction {
        match key {
            FlipperKey::Back | FlipperKey::Escape => KeyAction::Close,
            FlipperKey::Ok | FlipperKey::Run if self.error.is_some() || self.timed_out => {
                self.error = None;
                self.timed_out = false;
                self.frame = None;
                self.processing = None;
                self.scanner = Some(CameraQrScanner::spawn(self.filter, self.timeout_secs));
                KeyAction::Redraw
            }
            _ if self.scanner.as_mut().is_some_and(|s| s.control_key(key)) => KeyAction::Redraw,
            _ => KeyAction::Consumed,
        }
    }

    pub fn poll(&mut self, spin_frame_ms: i32) -> SessionPoll {
        let mut dirty = false;

        if let Some(scanner) = self.scanner.as_mut() {
            dirty |= scanner.tick(Instant::now());
            if let Some(img) = scanner.poll_frame() {
                self.frame = Some(img);
                dirty = true;
            }
            if let Some(outcome) = scanner.try_finish() {
                self.scanner = None;
                match outcome {
                    Ok(ScanOutcome::Decoded(payload)) => {
                        if let Some(handler) = self.handler.clone() {
                            let (tx, rx) = std::sync::mpsc::channel();
                            std::thread::spawn(move || {
                                let _ = tx.send(handler(payload));
                            });
                            self.processing = Some(rx);
                            self.spin_since = Instant::now();
                            self.spin = 0;
                        } else {
                            return SessionPoll::Closed(None);
                        }
                    }
                    Ok(ScanOutcome::TimedOut) => {
                        self.timed_out = true;
                    }
                    Ok(ScanOutcome::Cancelled) => {
                        return SessionPoll::Closed(None);
                    }
                    Err(e) => {
                        self.error = Some(e);
                    }
                }
                dirty = true;
            }
        }

        if let Some(rx) = &self.processing {
            let step = self.spin_since.elapsed().as_millis() / spin_frame_ms.max(1) as u128;
            let frame = (step % flipper_ui::theme::metric::SPIN_FRAMES.max(1) as u128) as i32;
            if frame != self.spin {
                self.spin = frame;
                dirty = true;
            }
            match rx.try_recv() {
                Ok(Ok(lines)) => return SessionPoll::Closed(Some(lines)),
                Ok(Err(why)) => {
                    self.processing = None;
                    self.error = Some(why);
                    dirty = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.processing = None;
                    self.error = Some("QR action interrupted".into());
                    dirty = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        if dirty {
            SessionPoll::Redraw
        } else {
            SessionPoll::Unchanged
        }
    }

    pub fn apply(screen: &flipper_ui::ui::Root, session: Option<&Self>) {
        use flipper_ui::theme::metric as m;
        let Some(scan) = session else {
            screen.set_qr_modal_open(false);
            return;
        };
        let layout = flipper_ui::wifi::qr_layout();
        let col_w = layout.frame_w - m::WIFI_QR_TEXT_X - 8;
        let busy = scan.processing.is_some();

        screen.set_qr_modal_tab(scan.copy.tab.into());
        screen.set_qr_modal_x(layout.frame_x as f32);
        screen.set_qr_modal_w(layout.frame_w as f32);
        screen.set_qr_modal_y(layout.frame_y as f32);
        screen.set_qr_modal_h(layout.frame_h as f32);
        screen.set_qr_modal_image(scan.frame.clone().unwrap_or_default());
        screen.set_qr_modal_reticle(!busy && scan.error.is_none() && !scan.timed_out);
        screen.set_qr_modal_countdown(countdown(scan.scanner.as_ref()));
        screen.set_qr_modal_busy(busy);
        screen.set_qr_modal_spin_frame(scan.spin);
        screen.set_qr_modal_toast("".into());

        screen.set_qr_modal_buttons(scan_buttons(
            scan.scanner.as_ref(),
            scan.timed_out || scan.error.is_some(),
        ));
        if busy {
            screen.set_qr_modal_title(scan.copy.busy_title.into());
            screen.set_qr_modal_lines(super::menus::labels(&[
                &scan.copy.busy_lines[0],
                &scan.copy.busy_lines[1],
            ]));
        } else if scan.timed_out {
            screen.set_qr_modal_title("No QR code found".into());
            screen.set_qr_modal_lines(super::menus::labels(&[
                "Scan timed out.",
                scan.copy.timeout_hint,
            ]));
        } else if let Some(err) = &scan.error {
            let l1 = flipper_ui::wifi::one_line(err, col_w);
            screen.set_qr_modal_title("QR Scan Failed".into());
            screen.set_qr_modal_lines(super::menus::labels(&[&l1, "Close Camera app"]));
        } else {
            screen.set_qr_modal_title(scan.copy.prompt_title.into());
            screen.set_qr_modal_lines(super::menus::labels(
                &scan.copy.prompt_lines.each_ref().map(String::as_str),
            ));
        }
        screen.set_qr_modal_open(true);
    }
}

/// Keep phone-facing codes at version 4 or below. At level L a version 4
/// code holds 78 bytes, but more digits or QR-alphanumeric characters fit.
fn phone_code(payload: &str) -> Option<qrcodegen::QrCode> {
    use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};
    if payload.is_empty() || payload.len() > 90 {
        return None;
    }
    let segments = QrSegment::make_segments(payload);
    [QrCodeEcc::Medium, QrCodeEcc::Low].into_iter().find_map(|level| {
        QrCode::encode_segments_advanced(
            &segments,
            level,
            Version::MIN,
            Version::new(4),
            None,
            false,
        )
        .ok()
    })
}

pub fn encode_qr_image(payload: &str) -> Option<slint::Image> {
    phone_image(payload, flipper_ui::theme::metric::WIFI_QR_CODE as u32)
}

pub fn phone_image(payload: &str, side: u32) -> Option<slint::Image> {
    let code = phone_code(payload)?;
    let n = code.size() as u32;
    let scale = side / (n + 8);
    if scale == 0 {
        return None;
    }
    let inset = (side - n * scale) / 2;
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(side, side);
    buffer.make_mut_bytes().fill(u8::MAX);
    for y in 0..n * scale {
        for x in 0..n * scale {
            if code.get_module((x / scale) as i32, (y / scale) as i32) {
                let i = ((y + inset) * side + x + inset) as usize;
                buffer.make_mut_slice()[i] = slint::Rgb8Pixel::default();
            }
        }
    }
    Some(slint::Image::from_rgb8(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_scanner(preview_path: PathBuf) -> CameraQrScanner {
        CameraQrScanner {
            rx: std::sync::mpsc::channel().1,
            preview_path,
            cancel_path: PathBuf::new(),
            finished: true,
            seq: 0,
            zoomed: None,
            extensions: 0,
            deadline: Instant::now(),
            seconds_left: 14,
        }
    }

    #[test]
    fn scanner_buttons_replace_the_page_actions_and_follow_camera_state() {
        use crate::cz::{menus, soft_keys::shown, tunnel, wifi_qr_ui::QrScan};
        use flipper_ui::ui::Screen;
        use slint::ComponentHandle;

        let window = flipper_ui::slint_render::FlipperSlintPlatform::install();
        let screen = menus::build();
        screen.show().unwrap();
        screen.set_screen(Screen::Wifi);
        let show = |scanner, timed_out| {
            let modal = crate::wifi::Modal::ScanQr(QrScan {
                scanner,
                timed_out,
                frame: None,
                joining_ssid: None,
                error: None,
            });
            crate::apply_wifi(
                &screen,
                &flipper_ui::net::Net { wifi_enabled: true, ..Default::default() },
                0,
                &modal,
                None,
                crate::WifiModalState { spin: 0, toast: "", busy: false, pressed: -1 },
            );
            slint::platform::update_timers_and_animations();
            let pixels = flipper_ui::slint_render::render_frame(&window).unwrap();
            let bar =
                usize::from(flipper_ui::PANEL_W) * flipper_ui::theme::metric::BUTTON_H as usize;
            pixels[pixels.len() - bar..].to_vec()
        };
        let starting = show(Some(test_scanner(PathBuf::new())), false);
        assert_eq!(shown(&screen).unwrap(), ["Cancel", "", "", "", ""]);
        let mut camera = test_scanner(PathBuf::new());
        camera.zoomed = Some(false);
        camera.extensions = 1;
        let active = show(Some(camera), false);
        assert_ne!(starting, active);
        assert_eq!(screen.get_wifi_qr_countdown(), "14s remaining");
        assert_eq!(slint::Model::row_count(&screen.get_wifi_qr_lines()), 1);
        assert_eq!(shown(&screen).unwrap(), ["Cancel", "", "Zoom 1x", "", "+10s"]);
        assert_ne!(show(None, true), active);
        assert!(screen.get_wifi_qr_countdown().is_empty());
        assert_eq!(shown(&screen).unwrap(), ["Back", "", "", "", "Retry"]);

        screen.set_screen(Screen::Menu);
        screen.set_menu_buttons(menus::labels(&["Back", "", "", "", ""]));
        let mut session = tunnel::demo_qr_session();
        let mut camera = test_scanner(PathBuf::new());
        camera.zoomed = Some(true);
        camera.extensions = 1;
        session.scanner = Some(camera);
        QrScanSession::apply(&screen, Some(&session));
        assert_eq!(shown(&screen).unwrap(), ["Cancel", "", "Zoom 2x", "", "+10s"]);
        QrScanSession::apply(&screen, None);
        assert_eq!(shown(&screen).unwrap(), ["Back", "", "", "", ""]);
    }

    #[test]
    fn color_preview_and_zoom_share_the_header_without_changing_pixels() {
        let path = std::env::temp_dir().join(format!("cz-preview-{}.shm", std::process::id()));
        let mut data = vec![0; PREVIEW_HDR_LEN];
        data[..4].copy_from_slice(&PREVIEW_MAGIC.to_le_bytes());
        data[4] = 2;
        data[8] = PREVIEW_W as u8;
        data[10] = PREVIEW_H as u8;
        data[12] = 1;
        data[14] = 1;
        data[15] = 1;
        data.extend([215, 60, 12].repeat(PREVIEW_LEN));
        std::fs::write(&path, &data).unwrap();
        let mut scanner = test_scanner(path.clone());
        let end = scanner.deadline;
        assert!(scanner.tick(end - std::time::Duration::from_millis(1001)));
        assert_eq!(scanner.seconds_left, 2);
        assert!(scanner.tick(end - std::time::Duration::from_millis(1000)));
        assert_eq!(scanner.seconds_left, 1);
        assert!(scanner.tick(end));
        assert_eq!(scanner.seconds_left, 0);
        assert!(!scanner.tick(end + std::time::Duration::from_secs(1)));
        let frame = scanner.poll_frame().unwrap().to_rgb8().unwrap();
        assert_eq!(frame.as_bytes(), &data[PREVIEW_HDR_LEN..]);
        assert!(scanner.poll_frame().is_none());
        assert!(!scanner.control_key(FlipperKey::Left));
        assert!(scanner.control_key(FlipperKey::Right));
        assert!(!scanner.control_key(FlipperKey::Right));
        data[13] = 2;
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(scanner.control_key(FlipperKey::Power));
        data[13] = 0;
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(scanner.control_key(FlipperKey::Power));
        data[13] = 2;
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(scanner.control_key(FlipperKey::Run));
        assert!(scanner.control_key(FlipperKey::Run));
        data[15] = 3;
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(scanner.deadline, end + Duration::from_secs(20));
        assert_eq!(scanner.seconds_left, 20);
        assert!(scanner.tick(end + Duration::from_secs(19)));
        assert_eq!(scanner.seconds_left, 1);
        assert!(scanner.control_key(FlipperKey::Left));
        assert_eq!(scanner.zoomed, Some(false));

        data[4] = 4;
        data[12..16].fill(0);
        data.truncate(PREVIEW_HDR_LEN + PREVIEW_LEN);
        std::fs::write(&path, data).unwrap();
        assert!(scanner.poll_frame().is_some());
        assert!(!scanner.control_key(FlipperKey::Run));
        assert!(!scanner.control_key(FlipperKey::Power));
        assert_eq!(scanner.zoomed, None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn shared_codes_fill_the_card_and_keep_a_quiet_zone() {
        let card = flipper_ui::theme::metric::WIFI_QR_CODE as usize;
        // Byte mode uses M when possible and falls back to L for 63..=78 bytes.
        for (len, modules) in [(12, 21), (60, 33), (78, 33)] {
            let scale = card / (modules + 8);
            let image = encode_qr_image(&"a".repeat(len)).unwrap().to_rgb8().unwrap();
            assert_eq!((image.width() as usize, image.height() as usize), (card, card));
            let px = image.as_slice();
            let dark: Vec<usize> = (0..px.len()).filter(|&i| px[i] != px[0]).collect();
            let quiet = (card - modules * scale) / 2;
            assert!(quiet >= 4 * scale);
            // The finder patterns reach the first row, both sides and the last row.
            let columns = dark.iter().map(|i| i % card);
            assert_eq!(dark[0] / card, quiet);
            assert_eq!(dark[dark.len() - 1] / card, quiet + modules * scale - 1);
            assert_eq!(columns.clone().min(), Some(quiet));
            assert_eq!(columns.max(), Some(quiet + modules * scale - 1));
        }
        assert!(phone_code(&"a".repeat(79)).is_none());
        assert!(phone_code(&"A".repeat(90)).is_some());
        assert!(phone_code(&"1".repeat(91)).is_none());
    }

    #[test]
    fn extract_qr_payload_preserves_multiline_configs_and_strips_symbol_prefix() {
        let wg = "QR-Code\t[Interface]\nPrivateKey = abc=\nAddress = 10.0.0.2/32\n\n[Peer]\nPublicKey = def=\n";
        assert_eq!(
            extract_qr_payload(wg).as_deref(),
            Some(
                "[Interface]\nPrivateKey = abc=\nAddress = 10.0.0.2/32\n\n[Peer]\nPublicKey = def="
            )
        );
        assert_eq!(
            extract_qr_payload("QR-Code\tvless://uuid@example.com:443?security=tls#hk").as_deref(),
            Some("vless://uuid@example.com:443?security=tls#hk")
        );
        assert_eq!(extract_qr_payload("   \n\t  "), None);
        assert_eq!(
            extract_qr_payload("QR-Code\t  one\r\n\ttwo  \n\n").as_deref(),
            Some("  one\r\n\ttwo  \n")
        );
    }

    #[test]
    fn filter_cli_flags_match_cz_qr_scan_contract() {
        assert_eq!(QrFilter::Any.cli_flag(), None);
        assert_eq!(QrFilter::WifiOnly.cli_flag(), Some("--wifi-only"));
        assert_eq!(QrFilter::TunnelOnly.cli_flag(), Some("--tunnel-only"));
    }
}
