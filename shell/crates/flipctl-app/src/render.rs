//! An app drawn headlessly, as the panel would get it, for the app's own tests.
//!
//! The same software renderer the device runs, on a window of panel size with no
//! compositor behind it, so a test reads the very bytes that would go to glass. An
//! app built with [`main!`](crate::main) gets `flipctl_pages::shot` for this; one with
//! a page of its own shows it after [`panel`] and calls [`frame`].

use std::path::Path;
use std::rc::Rc;

use flipper_ui::slint_render::{render_frame, render_rotated, FlipperSlintPlatform};
use flipper_ui::Rotate;
use slint::platform::software_renderer::MinimalSoftwareWindow;

use crate::theme::{PANEL_H, PANEL_W};

/// The panel, once per thread: installing the platform twice is a panic, and tests
/// run in a thread each.
pub fn panel() -> Rc<MinimalSoftwareWindow> {
    thread_local! {
        static WINDOW: Rc<MinimalSoftwareWindow> = FlipperSlintPlatform::install();
    }
    WINDOW.with(Rc::clone)
}

/// A portrait page's window (`PANEL_H` by `PANEL_W`), once per thread.
pub fn portrait_panel() -> Rc<MinimalSoftwareWindow> {
    thread_local! {
        static WINDOW: Rc<MinimalSoftwareWindow> =
            FlipperSlintPlatform::install_sized(u32::from(PANEL_H), u32::from(PANEL_W));
    }
    WINDOW.with(Rc::clone)
}

/// What the window shows now, 24-bit RGB bytes (`w * h * 3`).
pub fn frame(window: &MinimalSoftwareWindow) -> Vec<u8> {
    slint::platform::update_timers_and_animations();
    let rendered = render_frame(window).expect("frame");
    let mut out = Vec::with_capacity(rendered.len() * 3);
    for px in rendered {
        let (r, g, b) = px.to_rgb8();
        out.extend_from_slice(&[r, g, b]);
    }
    out
}

/// What a portrait window shows, turned onto the panel as 24-bit RGB bytes (`w * h * 3`).
pub fn portrait_frame(window: &MinimalSoftwareWindow, turn: Rotate) -> Vec<u8> {
    slint::platform::update_timers_and_animations();
    let rendered = render_rotated(window, crate::portrait::rotation(turn)).expect("a turned frame");
    let mut out = Vec::with_capacity(rendered.len() * 3);
    for px in rendered {
        let (r, g, b) = px.to_rgb8();
        out.extend_from_slice(&[r, g, b]);
    }
    out
}

/// A frame as a 24-bit RGB PNG at panel size.
pub fn save(path: &Path, frame: &[u8]) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("create the directory");
    }
    let file = std::fs::File::create(path).expect("create png");
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(file), u32::from(PANEL_W), u32::from(PANEL_H));
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().expect("png header").write_image_data(frame).expect("png data");
}
