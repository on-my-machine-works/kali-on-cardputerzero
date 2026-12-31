//! The USB, Bluetooth, IR and system monitor apps, and BadUSB (`kali-usb-deck`).
//!
//! `cz-deck` runs them under this name. Modes that moved to other apps are passed on to
//! them.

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

fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn page_app(args: &[String]) -> Box<dyn App> {
    if has(args, "--bt-deck") {
        Box::new(BtArsenal::new())
    } else if has(args, "--ir-deck") {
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

/// The modes without a window, and their exit status. A mode that moved replaces this
/// process.
pub fn cli(args: &[String]) -> Option<i32> {
    if args.first().is_some_and(|a| a == "--badusb") {
        return Some(badusb::main(&args[1..]));
    }
    let why = forward::exec_moved(args).err()?;
    eprintln!("kali-usb-deck: {why}");
    Some(1)
}

pub fn run(args: &[String]) -> Result<(), slint::PlatformError> {
    if has(args, "--sysmon") {
        sysmon::run()
    } else if has(args, "--bt-hid") {
        bt_hid::run()
    } else {
        flipctl_pages::run(DynApp(page_app(args)))
    }
}

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The app's page as the panel would get it.
#[cfg(test)]
pub(crate) fn shot(app: impl App) -> cz_kit::shot::Frame {
    use slint::ComponentHandle as _;
    let _screen = cz_kit::shot::install();
    let (page, screen) = flipctl_pages::open().expect("open the pages");
    flipctl_app::app::Screen::set_status(&screen, &flipctl_app::Status::default());
    flipctl_app::app::Driver::new(app, screen).draw();
    page.show().expect("show");
    cz_kit::shot::capture()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flipctl_app::theme_choice::ThemeChoice;
    use ir_arsenal::parse_flipper_ir;

    #[test]
    fn renders_every_page_app_320x170() {
        for app in [
            Box::new(UsbArsenal::new()) as Box<dyn App>,
            Box::new(BtArsenal::new()),
            Box::new(IrArsenal::new()),
        ] {
            let frame = shot(DynApp(app));
            assert!(frame.distinct_in(0, frame.width, 0, frame.height) > 1);
        }

        let sample_ir = include_str!("../../../../overlays/payloads/tv-universal.ir");
        let ir_sigs = parse_flipper_ir(sample_ir);
        assert!(ir_sigs.len() >= 6);
        for sig in &ir_sigs {
            assert_eq!(sig.pulses.len() % 2, 1, "LIRC TX requires odd pulse count");
        }

        // Every theme paints its own ground: the commonest pixel of a frame is the
        // palette's canvas (`white`), and no two themes produce the same frame.
        let mut themed = Vec::new();
        for choice in ThemeChoice::ALL {
            std::env::set_var("FLIPCTL_THEME", choice.slug());
            let frame = shot(UsbArsenal::new());
            let mut counts = std::collections::HashMap::new();
            for px in &frame.pixels {
                *counts.entry((px.r, px.g, px.b)).or_insert(0usize) += 1;
            }
            let ground = counts.into_iter().max_by_key(|(_, n)| *n).unwrap().0;
            assert_eq!(ground, choice.palette().white, "{} paints its canvas token", choice.slug());
            assert!(!themed.contains(&frame.pixels), "{} repeats another theme", choice.slug());
            frame.save_png(
                cz_kit::shot::shot_dir().join(format!("kali-usb-deck/usb-{}.png", choice.slug())),
            );
            themed.push(frame.pixels);
        }
        std::env::remove_var("FLIPCTL_THEME");
    }
}
