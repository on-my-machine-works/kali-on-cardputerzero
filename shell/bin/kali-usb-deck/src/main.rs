//! Multi-call 320x170 Wayland app deck for CardputerZero (`kali-usb-deck`).
//!
//! Packs the USB, Bluetooth, IR and system monitor apps into one binary so Slint and
//! pixel fonts are linked once. Modes that moved to other apps are passed on to them.

mod badusb;
mod bt_arsenal;
mod bt_hid;
mod forward;
mod ir_arsenal;
mod net_util;
mod passive;
mod sysmon;
mod usb_arsenal;

use std::time::Duration;

use flipctl_app::{App, Key, Page, Ui};

use bt_arsenal::BtArsenal;
use ir_arsenal::IrArsenal;
use usb_arsenal::UsbArsenal;

fn main_entry() -> Box<dyn App> {
    let has = |f: &str| std::env::args().any(|a| a == f);
    if has("--bt-deck") {
        Box::new(BtArsenal::new())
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
    fn buttons_for(&self, ui: &Ui) -> [&str; 5] {
        self.0.buttons_for(ui)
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--badusb") {
        std::process::exit(badusb::main(&args[1..]));
    }
    if let Err(why) = forward::exec_moved(&args) {
        eprintln!("kali-usb-deck: {why}");
        std::process::exit(1);
    }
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
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use ir_arsenal::parse_flipper_ir;
    use std::path::PathBuf;

    #[test]
    fn renders_every_page_app_320x170() {
        let frame_bytes =
            usize::from(flipctl_app::theme::PANEL_W) * usize::from(flipctl_app::theme::PANEL_H) * 3;
        let usb_frame = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
        assert_eq!(usb_frame.len(), frame_bytes);

        let bt_frame = flipctl_pages::shot(BtArsenal::new(), flipctl_app::Status::default());
        assert_eq!(bt_frame.len(), frame_bytes);

        let ir_frame = flipctl_pages::shot(IrArsenal::new(), flipctl_app::Status::default());
        assert_eq!(ir_frame.len(), frame_bytes);

        let sample_ir = include_str!("../../../../overlays/payloads/tv-universal.ir");
        let ir_sigs = parse_flipper_ir(sample_ir);
        assert!(ir_sigs.len() >= 6);
        for sig in &ir_sigs {
            assert_eq!(sig.pulses.len() % 2, 1, "LIRC TX requires odd pulse count");
        }

        // Every theme paints its own ground: the commonest pixel of a frame is the
        // palette's canvas (`white`) as RGB565 delivers it, and no two themes
        // produce the same frame.
        let mut themed: Vec<Vec<u8>> = Vec::new();
        for choice in flipctl_app::theme_choice::ThemeChoice::ALL {
            std::env::set_var("FLIPCTL_THEME", choice.slug());
            let frame = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
            assert_eq!(frame.len(), frame_bytes);
            let mut counts = std::collections::HashMap::new();
            for px in frame.as_chunks::<3>().0 {
                *counts.entry(*px).or_insert(0usize) += 1;
            }
            let ground = counts.into_iter().max_by_key(|(_, n)| *n).unwrap().0;
            let (r, g, b) = choice.palette().white;
            let (r, g, b) = flipctl_app::pixel::Gray8::from_rgb(r, g, b).to_rgb8();
            assert_eq!(ground, [r, g, b], "{} paints its canvas token", choice.slug());
            assert!(!themed.contains(&frame), "{} repeats another theme", choice.slug());
            themed.push(frame);
        }
        std::env::remove_var("FLIPCTL_THEME");

        if let Some(dir) = std::env::var_os("CZ_SHOT_DIR") {
            let dir = PathBuf::from(dir);
            for (slug, name) in [
                ("kali-dark", "kali_dark_usb_arsenal.png"),
                ("og-flipper", "og_flipper_usb_arsenal.png"),
                ("flipper-mono", "flipper_mono_usb_arsenal.png"),
                ("catppuccin-mocha", "catppuccin_mocha_usb_arsenal.png"),
            ] {
                std::env::set_var("FLIPCTL_THEME", slug);
                let frame = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
                flipctl_app::render::save(&dir.join(name), &frame);
            }
            std::env::set_var("FLIPCTL_THEME", "kali-dark");
            let usb_dark = flipctl_pages::shot(UsbArsenal::new(), flipctl_app::Status::default());
            flipctl_app::render::save(&dir.join("cz_kali_usb_arsenal.png"), &usb_dark);
            std::env::remove_var("FLIPCTL_THEME");
        }
    }
}
