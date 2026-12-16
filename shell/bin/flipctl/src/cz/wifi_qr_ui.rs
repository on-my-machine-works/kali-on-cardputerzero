//! Wi-Fi `WIFI:...;;` QR viewfinder & `Share Wi-Fi QR` adapter built on top of
//! the shared [`super::qr_scanner`] module.

use flipper_ui::wifi::{parse_wifi_qr, WifiQr};

pub use super::qr_scanner::encode_qr_image as share_qr_image;
use super::qr_scanner::{CameraQrScanner, QrFilter, ScanOutcome};

pub struct QrScanner {
    inner: CameraQrScanner,
}

impl QrScanner {
    pub fn spawn() -> Self {
        Self { inner: CameraQrScanner::spawn(QrFilter::WifiOnly, 14.0) }
    }

    pub fn poll_frame(&mut self) -> Option<slint::Image> {
        self.inner.poll_frame()
    }

    pub fn try_finish(&mut self) -> Option<Result<Option<WifiQr>, String>> {
        let outcome = self.inner.try_finish()?;
        Some(match outcome {
            Ok(ScanOutcome::Decoded(raw)) => match parse_wifi_qr(&raw) {
                Some(qr) => Ok(Some(qr)),
                None => Err("Not a Wi-Fi QR code".into()),
            },
            Ok(ScanOutcome::TimedOut | ScanOutcome::Cancelled) => Ok(None),
            Err(e) => Err(e),
        })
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
        Self { scanner: Some(QrScanner::spawn()), frame: None, joining_ssid: None, error: None }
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
