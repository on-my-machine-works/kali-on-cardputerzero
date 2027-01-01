//! cz-kit: the shared 320x170 chrome every cz-deck app is drawn with.
//!
//! * [`geometry`]: the shell's 320x170 budget (13px status bar, breadcrumb,
//!   body from y28, 14px soft tabs over keys 4..8), plus [`geometry::fit`]
//!   which pre-trims text to a column.
//! * [`keys`]: the keyboard contract (arrows / F X Z C / K J, Enter,
//!   Backspace, Esc, 4-8, Ctrl+K, `/`) as one [`keys::DeckKey`] enum.
//! * [`nav`]: a list controller that keeps the selection on screen (the
//!   `ensure-row-visible` contract) and yields only the visible window.
//! * [`theme`]: the shell's own palette (Kali Dark / OG Flipper / Flipper
//!   Mono / Catppuccin Mocha) and status bar, kept live with [`attach_panel!`].
//! * [`system`]: Stealth and Passive, Web KVM / SSH presence, interface addresses.
//! * [`screen`]: a whole screen as plain data, pushed to the window with
//!   [`apply_screen!`] (`DeckBody` + the `DeckView` global).
//! * [`shutdown`]: SIGTERM/SIGINT -> quit the Slint loop, with cleanup hooks.
//! * [`build`] (feature `build`): compile an app's `.slint` against `@cz-kit`.
//! * [`shot`] (feature `shot`): headless 320x170 software-renderer captures.
//!
//! The Slint half lives in `ui/` and is imported by apps as
//! `import { DeckScaffold, DeckTable, ... } from "@cz-kit/kit.slint";`.
//! Custom canvases compile their own copy of these components. The Rust glue
//! that touches generated types is provided as macros ([`apply_theme!`],
//! [`slint_rows!`], [`slint_softkeys!`], [`slint_kvs!`], [`slint_chips!`]).

pub mod audio;
pub mod geometry;
pub mod keys;
pub mod model;
pub mod nav;
pub mod qr;
pub mod screen;
pub mod shutdown;
pub mod system;
pub mod theme;

/// Generated bindings shared by apps that draw a standard DeckBody.
#[cfg(feature = "window")]
pub mod window {
    slint::include_modules!();

    impl AppWindow {
        pub fn apply_screen(&self, screen: &crate::screen::Screen) {
            crate::apply_screen!(self, screen);
        }
    }
}

#[cfg(feature = "build")]
pub mod build;
#[cfg(feature = "hub")]
pub mod picker;
#[cfg(feature = "shot")]
pub mod shot;

/// Re-exported so the conversion macros resolve `slint` from any app.
pub use slint;

#[cfg(feature = "hub")]
pub use cz_hub;

pub use geometry::{fit, fit_px, fit_title_px, row_px, title_px};
pub use keys::DeckKey;
pub use model::{Chip, Kv, Row, Softkey, Tone};
pub use nav::{ListNav, ViewStack};
pub use theme::ThemeChoice;

/// The shell's app framework: tokens, widgets, fonts, status and palette.
pub use flipctl_app;

/// Absolute path of cz-kit's `ui/` directory (the `@cz-kit` library path).
pub const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui");

/// Prefer the software renderer on winit even if the environment asks for
/// something else, and make sure no GPU/GL path is ever selected.
pub fn init_backend_env() {
    // Only `winit-software` is compiled in; the variable just documents it and
    // stops a stray SLINT_BACKEND=femtovg from failing startup.
    std::env::set_var("SLINT_BACKEND", "winit-software");
    // One malloc arena: glibc otherwise gives every runner and reader thread
    // its own, which kept 7-16 MiB of freed heap resident and pushed the apps
    // past the 18 MiB idle budget. These threads allocate little and rarely
    // contend. Called first in every app's run(), before any thread exists.
    #[cfg(target_env = "gnu")]
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: mallopt only adjusts allocator tuning; no thread is running yet.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, 1);
        }
    }
}
