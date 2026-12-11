//! Colour themes: Kali Dark, OG Flipper and Flipper Mono. Colours are RGB565, the
//! LCD's own format.

use crate::term::{cspec_idx, Colors, CSPEC_DEF_BG, CSPEC_DEF_FG};

pub const fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    KaliDark,
    OgFlipper,
    FlipperMono,
}

/// The saved theme choice: Auto follows the shell (`czctl`) theme.
pub const TPREF_COUNT: u8 = 4;

pub fn from_pref(pref: u8, system: Theme) -> Theme {
    match pref {
        1 => Theme::KaliDark,
        2 => Theme::OgFlipper,
        3 => Theme::FlipperMono,
        _ => system,
    }
}

impl Theme {
    /// The shell's theme name: anything with "og" is OG Flipper, with "mono" Flipper
    /// Mono, and the rest Kali Dark.
    pub fn from_name(name: &str) -> Theme {
        let name =
            name.split(|c: char| c.is_ascii_whitespace()).next().unwrap_or("").to_ascii_lowercase();
        if name.contains("og") {
            Theme::OgFlipper
        } else if name.contains("mono") {
            Theme::FlipperMono
        } else {
            Theme::KaliDark
        }
    }

    pub fn bg(self) -> u16 {
        match self {
            Theme::OgFlipper => rgb565(0xff, 0x82, 0x00),
            Theme::FlipperMono => rgb565(0xff, 0xff, 0xff),
            Theme::KaliDark => rgb565(0x08, 0x0c, 0x16),
        }
    }

    pub fn fg(self) -> u16 {
        match self {
            Theme::OgFlipper | Theme::FlipperMono => rgb565(0, 0, 0),
            Theme::KaliDark => rgb565(0xeb, 0xf3, 0xff),
        }
    }

    pub fn cursor_bg(self) -> u16 {
        match self {
            Theme::OgFlipper | Theme::FlipperMono => rgb565(0, 0, 0),
            Theme::KaliDark => rgb565(0x38, 0xbc, 0xff),
        }
    }

    pub fn cursor_fg(self) -> u16 {
        match self {
            Theme::OgFlipper => rgb565(0xff, 0x82, 0x00),
            Theme::FlipperMono => rgb565(0xff, 0xff, 0xff),
            Theme::KaliDark => rgb565(0x08, 0x0c, 0x16),
        }
    }

    /// Text on an active (filled) pill.
    pub fn on_active(self) -> u16 {
        if self == Theme::KaliDark {
            rgb565(255, 255, 255)
        } else {
            self.bg()
        }
    }

    fn ansi16(self, idx: usize, is_bg: bool) -> u16 {
        let idx = idx & 15;
        match self {
            Theme::KaliDark => {
                const PAL: [[u8; 3]; 16] = [
                    [8, 12, 22],
                    [235, 72, 86],
                    [38, 214, 128],
                    [245, 194, 48],
                    [54, 138, 255],
                    [182, 102, 255],
                    [56, 200, 250],
                    [235, 243, 255],
                    [112, 132, 165],
                    [255, 104, 116],
                    [78, 242, 158],
                    [255, 220, 88],
                    [102, 172, 255],
                    [212, 142, 255],
                    [108, 232, 255],
                    [255, 255, 255],
                ];
                let [r, g, b] = PAL[idx];
                rgb565(r, g, b)
            }
            Theme::OgFlipper => {
                if is_bg {
                    return match idx {
                        0 => rgb565(0xff, 0x82, 0x00),
                        7 | 15 => rgb565(0, 0, 0),
                        _ => rgb565(0xd8, 0x68, 0x00),
                    };
                }
                const FG: [[u8; 3]; 16] = [
                    [0, 0, 0],
                    [92, 0, 0],
                    [0, 52, 18],
                    [76, 28, 0],
                    [0, 28, 88],
                    [68, 0, 72],
                    [0, 46, 68],
                    [0, 0, 0],
                    [84, 38, 0],
                    [112, 0, 0],
                    [0, 62, 22],
                    [64, 24, 0],
                    [0, 34, 104],
                    [78, 0, 84],
                    [0, 54, 78],
                    [0, 0, 0],
                ];
                let [r, g, b] = FG[idx];
                rgb565(r, g, b)
            }
            Theme::FlipperMono => {
                if is_bg {
                    return match idx {
                        0 => rgb565(0xff, 0xff, 0xff),
                        7 | 15 => rgb565(0, 0, 0),
                        _ => rgb565(0xd8, 0xd8, 0xd8),
                    };
                }
                if idx == 8 {
                    rgb565(0x55, 0x55, 0x55)
                } else {
                    rgb565(0, 0, 0)
                }
            }
        }
    }

    /// The colours programs can ask for (OSC 4/10/11/12).
    pub fn colors(self) -> Colors {
        let rgb = |c: u16| {
            let (r, g, b) = crate::render::rgb_of(c);
            [r, g, b]
        };
        Colors {
            fg: rgb(self.fg()),
            bg: rgb(self.bg()),
            cursor: rgb(self.cursor_bg()),
            ansi: std::array::from_fn(|i| rgb(self.resolve(cspec_idx(i as u8), false, false))),
        }
    }

    /// A cell colour on this theme. On the light themes a bright foreground is
    /// unreadable, so it falls back to the theme's text colour.
    pub fn resolve(self, spec: u16, is_bg: bool, bold: bool) -> u16 {
        if spec == CSPEC_DEF_BG {
            return if is_bg { self.bg() } else { self.fg() };
        }
        if spec == CSPEC_DEF_FG {
            return self.fg();
        }
        let light_fix = |r: u8, g: u8, b: u8| {
            if self != Theme::KaliDark && !is_bg {
                let lum = (r as u32 * 30 + g as u32 * 59 + b as u32 * 11) / 100;
                if lum > 95 {
                    return self.fg();
                }
            }
            rgb565(r, g, b)
        };
        if spec & 0xFF00 == 0x0100 {
            let mut idx = (spec & 0xFF) as usize;
            if idx < 16 {
                if !is_bg && bold && idx < 8 {
                    idx += 8;
                }
                return self.ansi16(idx, is_bg);
            }
            let (r, g, b) = if idx < 232 {
                let c = idx - 16;
                let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
                (level((c / 36) % 6), level((c / 6) % 6), level(c % 6))
            } else {
                let v = (8 + (idx - 232) * 10) as u8;
                (v, v, v)
            };
            return light_fix(r, g, b);
        }
        if spec & 0x8000 != 0 {
            let ch = |v: u16| ((v & 0x1F) as u32 * 255 / 31) as u8;
            return light_fix(ch(spec >> 10), ch(spec >> 5), ch(spec));
        }
        if is_bg {
            self.bg()
        } else {
            self.fg()
        }
    }

    pub fn chrome(self) -> Chrome {
        match self {
            Theme::OgFlipper => Chrome {
                bar_bg: rgb565(0xd8, 0x66, 0x00),
                border: rgb565(0, 0, 0),
                pill_idle: rgb565(0xff, 0x82, 0x00),
                pill_act: rgb565(0, 0, 0),
                text: rgb565(0, 0, 0),
                dim: rgb565(0x3a, 0x1a, 0x00),
                accent: rgb565(0, 0, 0),
                ok: rgb565(0x00, 0x44, 0x14),
                err: rgb565(0x78, 0x00, 0x00),
                panel: rgb565(0xf2, 0x78, 0x00),
            },
            Theme::FlipperMono => Chrome {
                bar_bg: rgb565(0xe4, 0xe4, 0xe4),
                border: rgb565(0, 0, 0),
                pill_idle: rgb565(0xff, 0xff, 0xff),
                pill_act: rgb565(0, 0, 0),
                text: rgb565(0, 0, 0),
                dim: rgb565(0x48, 0x48, 0x48),
                accent: rgb565(0, 0, 0),
                ok: rgb565(0, 0, 0),
                err: rgb565(0, 0, 0),
                panel: rgb565(0xf4, 0xf4, 0xf4),
            },
            Theme::KaliDark => Chrome {
                bar_bg: rgb565(12, 24, 48),
                border: rgb565(36, 62, 102),
                pill_idle: rgb565(18, 34, 62),
                pill_act: rgb565(40, 126, 238),
                text: rgb565(235, 243, 255),
                dim: rgb565(126, 152, 188),
                accent: rgb565(56, 196, 255),
                ok: rgb565(42, 218, 132),
                err: rgb565(248, 82, 96),
                panel: rgb565(14, 22, 38),
            },
        }
    }
}

/// Colours of the bars, soft keys and Quick Help.
#[derive(Clone, Copy)]
pub struct Chrome {
    pub bar_bg: u16,
    pub border: u16,
    pub pill_idle: u16,
    pub pill_act: u16,
    pub text: u16,
    pub dim: u16,
    pub accent: u16,
    pub ok: u16,
    pub err: u16,
    pub panel: u16,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{cspec_idx, cspec_rgb};

    #[test]
    fn names_map_like_the_shell() {
        assert_eq!(Theme::from_name("og_flipper\n"), Theme::OgFlipper);
        assert_eq!(Theme::from_name("Flipper-Mono"), Theme::FlipperMono);
        assert_eq!(Theme::from_name("kali"), Theme::KaliDark);
        assert_eq!(Theme::from_name(""), Theme::KaliDark);
    }

    #[test]
    fn bold_brightens_and_light_themes_keep_text_readable() {
        let k = Theme::KaliDark;
        assert_eq!(k.resolve(cspec_idx(1), false, true), k.ansi16(9, false));
        assert_eq!(k.resolve(cspec_idx(231), false, false), rgb565(255, 255, 255));
        let m = Theme::FlipperMono;
        assert_eq!(m.resolve(cspec_rgb(250, 250, 250), false, false), m.fg());
        assert_eq!(m.resolve(cspec_rgb(250, 250, 250), true, false), rgb565(255, 255, 255));
    }
}
