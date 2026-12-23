// The terminal's own source files, built into the crate that includes this file. cz-term
// is a program without a library, and its modules name each other through `crate::`, so
// they have to sit at the root: `include!("support/crate_root.rs");`.

#[allow(dead_code)]
#[path = "../../src/gfx.rs"]
mod gfx;
#[allow(dead_code)]
#[path = "../../src/marks.rs"]
mod marks;
#[allow(dead_code)]
#[path = "../../src/prefs.rs"]
mod prefs;
#[allow(dead_code)]
#[path = "../../src/reflow.rs"]
mod reflow;
#[allow(dead_code)]
#[path = "../../src/sixel.rs"]
mod sixel;
#[allow(dead_code)]
#[path = "../../src/term.rs"]
mod term;
#[allow(dead_code)]
#[path = "../../src/theme.rs"]
mod theme;
#[allow(dead_code)]
#[path = "../../src/tx.rs"]
mod tx;

/// All that the modules above use from the renderer, which would bring in the fonts and
/// the input code.
#[allow(dead_code)]
mod render {
    pub fn rgb_of(p: u16) -> (u8, u8, u8) {
        let c = |v: u16, max: u32| (v as u32 * 255 / max) as u8;
        (c(p >> 11, 31), c((p >> 5) & 0x3F, 63), c(p & 0x1F, 31))
    }
}

/// The version in XTVERSION replies, from `main.rs`.
#[allow(dead_code)]
pub const VERSION_NUM: &str = "test";
