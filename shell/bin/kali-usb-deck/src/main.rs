//! Multi-call 320x170 Wayland app deck for CardputerZero (`kali-usb-deck`).
//!
//! Packs all nine handheld Kali apps into one binary so Slint and pixel fonts are
//! linked once rather than nine times.

mod bt_arsenal;
mod bt_hid;
mod ir_arsenal;
mod lan_recon;
mod net_matrix;
mod net_util;
mod pkt_capture;
mod sysmon;
mod usb_arsenal;
mod wifi_recon;

use std::time::Duration;

use flipctl_app::{App, Key, Page, Ui};

use bt_arsenal::BtArsenal;
use ir_arsenal::IrArsenal;
use lan_recon::LanRecon;
use net_matrix::NetMatrix;
use pkt_capture::PktCapture;
use usb_arsenal::UsbArsenal;
use wifi_recon::WifiRecon;

fn main_entry() -> Box<dyn App> {
    let has = |f: &str| std::env::args().any(|a| a == f);
    if has("--net-matrix") {
        Box::new(NetMatrix::new())
    } else if has("--lan-scan") {
        Box::new(LanRecon::new())
    } else if has("--pkt-sniff") {
        Box::new(PktCapture::new())
    } else if has("--bt-deck") {
        Box::new(BtArsenal::new())
    } else if has("--wifi-recon") {
        Box::new(WifiRecon::new())
    } else if has("--ir-deck") {
        Box::new(IrArsenal::new())
    } else {
        Box::new(UsbArsenal::new())
    }
}

struct DynApp(Box<dyn App>);

impl App for DynApp {
    fn page(&self) -> Page {
        self.0.page()
    }
    fn buttons(&self) -> [&str; 5] {
        self.0.buttons()
    }
    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        self.0.key(key, ui)
    }
    fn every(&self) -> Option<Duration> {
        self.0.every()
    }
    fn tick(&mut self, ui: &mut Ui) {
        self.0.tick(ui);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

flipctl_app::pages!();

fn main() -> Result<(), slint::PlatformError> {
    let has = |f: &str| std::env::args().any(|a| a == f);
    if has("--sysmon") {
        sysmon::run()
    } else if has("--bt-hid") {
        bt_hid::run()
    } else {
        flipctl_pages::run(DynApp(main_entry()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use ir_arsenal::parse_flipper_ir;
    use wifi_recon::parse_iw_scan;

    #[test]
    fn renders_usb_arsenal_and_net_matrix_320x170() {
        let usb_frame = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
        assert_eq!(usb_frame.len(), 320 * 170 * 3);

        let net_frame = flipctl_pages::shot(NetMatrix::new(), flipctl_app::Status::default());
        assert_eq!(net_frame.len(), 320 * 170 * 3);

        let lan_frame = flipctl_pages::shot(LanRecon::new(), flipctl_app::Status::default());
        assert_eq!(lan_frame.len(), 320 * 170 * 3);

        let pkt_frame = flipctl_pages::shot(PktCapture::new(), flipctl_app::Status::default());
        assert_eq!(pkt_frame.len(), 320 * 170 * 3);

        let bt_frame = flipctl_pages::shot(BtArsenal::new(), flipctl_app::Status::default());
        assert_eq!(bt_frame.len(), 320 * 170 * 3);

        let wifi_frame = flipctl_pages::shot(WifiRecon::new(), flipctl_app::Status::default());
        assert_eq!(wifi_frame.len(), 320 * 170 * 3);

        let ir_frame = flipctl_pages::shot(IrArsenal::new(), flipctl_app::Status::default());
        assert_eq!(ir_frame.len(), 320 * 170 * 3);

        let sample_ir = include_str!("../../../../overlays/payloads/tv-universal.ir");
        let ir_sigs = parse_flipper_ir(sample_ir);
        assert!(ir_sigs.len() >= 6);
        for sig in &ir_sigs {
            assert_eq!(sig.pulses.len() % 2, 1, "LIRC TX requires odd pulse count");
        }

        let iw_sample = "\
BSS aa:bb:cc:dd:ee:01(on wlan0)\n\
\tfreq: 2437\n\
\tsignal: -48.00 dBm\n\
\tcapability: ESS Privacy ShortSlotTime\n\
\tSSID: LabNet\n\
\tRSN:\t * Version: 1\n";
        let bss = parse_iw_scan(iw_sample);
        assert_eq!(bss.len(), 1);
        assert_eq!(bss[0].channel, 6);
        assert_eq!(bss[0].security, "WPA2");

        if let Some(dir) = std::env::var_os("CZ_SHOT_DIR") {
            let dir = PathBuf::from(dir);
            for (slug, name) in [
                ("kali-dark", "kali_flipper_usb_arsenal.png"),
                ("og-flipper", "og_flipper_usb_arsenal.png"),
                ("flipper-mono", "flipper_mono_usb_arsenal.png"),
            ] {
                std::env::set_var("FLIPCTL_THEME", slug);
                let frame = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
                flipctl_app::render::save(&dir.join(name), &frame);
            }
            std::env::set_var("FLIPCTL_THEME", "kali-dark");
            let usb_dark = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
            let net_dark = flipctl_pages::shot(NetMatrix::new(), flipctl_app::Status::default());
            flipctl_app::render::save(&dir.join("cz_kali_usb_arsenal.png"), &usb_dark);
            flipctl_app::render::save(&dir.join("cz_kali_net_matrix.png"), &net_dark);
            std::env::remove_var("FLIPCTL_THEME");
        }
    }
}
