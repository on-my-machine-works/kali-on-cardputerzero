//! Wi-Fi `WIFI:...;;` QR viewfinder & `Share Wi-Fi QR` adapter built on top of
//! the shared [`super::qr_scanner`] module.

use flipper_ui::wifi::{parse_wifi_qr, WifiQr};

pub use super::qr_scanner::encode_qr_image as share_qr_image;
use super::qr_scanner::{CameraQrScanner, QrFilter, ScanOutcome};

pub struct QrScan {
    pub scanner: Option<CameraQrScanner>,
    pub timed_out: bool,
    pub frame: Option<slint::Image>,
    pub joining_ssid: Option<String>,
    pub error: Option<String>,
}

impl QrScan {
    pub fn open() -> Self {
        Self {
            scanner: Some(CameraQrScanner::spawn(QrFilter::WifiOnly, 14.0)),
            timed_out: false,
            frame: None,
            joining_ssid: None,
            error: None,
        }
    }

    pub fn try_finish(&mut self) -> Option<Result<ScanOutcome<WifiQr>, String>> {
        let outcome = self.scanner.as_mut()?.try_finish()?;
        self.scanner = None;
        Some(match outcome {
            Ok(ScanOutcome::Decoded(raw)) => parse_wifi_qr(&raw)
                .map(ScanOutcome::Decoded)
                .ok_or_else(|| "Not a Wi-Fi QR code".into()),
            Ok(ScanOutcome::TimedOut) => Ok(ScanOutcome::TimedOut),
            Ok(ScanOutcome::Cancelled) => Ok(ScanOutcome::Cancelled),
            Err(e) => Err(e),
        })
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

impl ShareQr {
    pub fn demo() -> Self {
        Self {
            ssid: "HomeLab".into(),
            open_net: false,
            hidden: false,
            image: share_qr_image("WIFI:T:WPA;S:HomeLab;P:correct-horse-battery;;")
                .expect("a short code fits"),
            back_name: "HomeLab".into(),
            back_title: "HomeLab".into(),
            back_active: true,
            back_selected: 0,
            back_scroll: 0,
        }
    }
}
