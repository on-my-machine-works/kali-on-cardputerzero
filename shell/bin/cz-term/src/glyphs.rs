//! Glyphs the bitmap fonts lack (CJK, most symbols, the rest of Unicode), drawn from
//! the system's TrueType fonts and cached as coverage masks.
//!
//! The fonts open on first use and stay mapped. `CZ_TERM_FONTS` replaces the list
//! with `path[#face]` entries split by `:`, for tests on a machine without them.

use ab_glyph::{point, Font as _, FontRef, GlyphId, OutlinedGlyph, PxScale};
use std::collections::HashMap;
use std::rc::Rc;
use unicode_width::UnicodeWidthChar;

/// Coverage (0..=255) over a box of whole cells, `w` x `h` pixels.
pub struct Mask {
    pub w: usize,
    pub h: usize,
    pub a: Vec<u8>,
}

const DEJAVU_MONO: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf";
const DEJAVU_SANS: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
const NOTO_CJK: &str = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc";
const CACHE_CAP: usize = 4096;

struct Source {
    path: String,
    face: u32,
    font: Option<FontRef<'static>>,
    tried: bool,
}

pub struct Fallback {
    sources: Vec<Source>,
    cache: HashMap<(u32, u16, u16), Option<Rc<Mask>>>,
}

impl Default for Fallback {
    fn default() -> Self {
        let list: Vec<(String, u32)> = match std::env::var("CZ_TERM_FONTS") {
            Ok(l) => l
                .split(':')
                .filter(|e| !e.is_empty())
                .map(|e| match e.split_once('#') {
                    Some((p, f)) => (p.to_string(), f.parse().unwrap_or(0)),
                    None => (e.to_string(), 0),
                })
                .collect(),
            Err(_) => vec![
                (DEJAVU_MONO.into(), 0),
                (DEJAVU_SANS.into(), 0),
                (NOTO_CJK.into(), cjk_face()),
            ],
        };
        Fallback {
            sources: list
                .into_iter()
                .map(|(path, face)| Source { path, face, font: None, tried: false })
                .collect(),
            cache: HashMap::new(),
        }
    }
}

/// The Noto CJK face for the locale: the collection holds JP, KR, SC, TC and HK
/// glyph forms, in that order. Simplified Chinese is the default.
fn cjk_face() -> u32 {
    let lang = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default();
    if lang.starts_with("ja") {
        0
    } else if lang.starts_with("ko") {
        1
    } else if lang.starts_with("zh_TW") {
        3
    } else if lang.starts_with("zh_HK") || lang.starts_with("zh_MO") {
        4
    } else {
        2
    }
}

/// The whole file, mapped read-only for the life of the process.
fn map_file(path: &str) -> Option<&'static [u8]> {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len() as usize;
    if len == 0 {
        return None;
    }
    // SAFETY: a private read-only mapping of a regular file that is never unmapped;
    // font files are not rewritten in place while the terminal runs.
    unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            f.as_raw_fd(),
            0,
        );
        if p == libc::MAP_FAILED {
            return None;
        }
        Some(std::slice::from_raw_parts(p as *const u8, len))
    }
}

impl Fallback {
    fn font(&mut self, i: usize) -> Option<&FontRef<'static>> {
        let s = &mut self.sources[i];
        if !s.tried {
            s.tried = true;
            s.font = map_file(&s.path)
                .and_then(|data| FontRef::try_from_slice_and_index(data, s.face).ok());
        }
        s.font.as_ref()
    }

    /// The glyph for `cp` in a box `cells` cells wide, or `None` when no font has it.
    pub fn get(&mut self, cp: u32, cw: usize, ch: usize, cells: usize) -> Option<Rc<Mask>> {
        let box_w = cw * cells;
        let key = (cp, box_w as u16, ch as u16);
        if let Some(m) = self.cache.get(&key) {
            return m.clone();
        }
        if self.cache.len() >= CACHE_CAP {
            self.cache.clear();
        }
        let mut found = None;
        if let Some(c) = char::from_u32(cp) {
            for i in 0..self.sources.len() {
                let Some(font) = self.font(i) else { continue };
                let id = font.glyph_id(c);
                if id.0 != 0 {
                    let mark = c.width() == Some(0);
                    found = Some(Rc::new(raster(font, id, box_w, ch, cells > 1, mark)));
                    break;
                }
            }
        }
        self.cache.insert(key, found.clone());
        found
    }
}

/// Draws one glyph to fit the box: as large as the cell height allows, its advance
/// centred, on the bitmap fonts' baseline, and moved inside when it sticks out. A combining
/// mark has its own size and height above the baseline, but its place is relative to the
/// character before it, so it is centred by its outline.
fn raster(font: &FontRef, id: GlyphId, box_w: usize, ch: usize, wide: bool, mark: bool) -> Mask {
    let mut m = Mask { w: box_w, h: ch, a: vec![0; box_w * ch] };
    let upem = font.units_per_em().unwrap_or(1000.0);
    let height = font.height_unscaled();
    let adv = font.h_advance_unscaled(id).max(1.0);
    let fill = if wide { 1.0 } else { 0.9 };
    let mut em = ch as f32 * fill;
    if !mark {
        em = em.min(box_w as f32 * upem / adv);
    }
    let outline = |em: f32| -> Option<OutlinedGlyph> {
        let scale = PxScale::from(em * height / upem);
        font.outline_glyph(id.with_scale_and_position(scale, point(0.0, 0.0)))
    };
    let Some(mut g) = outline(em) else { return m };
    let b = g.px_bounds();
    let shrink = (box_w as f32 / b.width()).min(ch as f32 / b.height());
    if shrink < 1.0 {
        em *= shrink;
        match outline(em) {
            Some(o) => g = o,
            None => return m,
        }
    }
    let b = g.px_bounds();
    let (gw, gh) = (b.width() as i32, b.height() as i32);
    let adv_px = adv * em / upem;
    let (room, start) = if mark { (b.width(), 0.0) } else { (adv_px, b.min.x) };
    let x0 = ((box_w as f32 - room) / 2.0 + start).round() as i32;
    let x0 = x0.min(box_w as i32 - gw).max(0);
    let base = ch as i32 - (ch as i32 / 6).max(1);
    let y0 = (base + b.min.y as i32).min(ch as i32 - gh).max(0);
    g.draw(|x, y, c| {
        let (px, py) = (x0 + x as i32, y0 + y as i32);
        if px >= 0 && py >= 0 && (px as usize) < box_w && (py as usize) < ch {
            // Small glyphs come out faint; lift the coverage a little.
            let v = (c * 1.2 * 255.0).min(255.0) as u8;
            let a = &mut m.a[py as usize * box_w + px as usize];
            *a = (*a).max(v);
        }
    });
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fonts_give_no_glyph() {
        let mut f = Fallback {
            sources: vec![Source {
                path: "/nonexistent.ttf".into(),
                face: 0,
                font: None,
                tried: false,
            }],
            cache: HashMap::new(),
        };
        assert!(f.get(0x4E2D, 6, 12, 2).is_none());
        assert!(f.cache.contains_key(&(0x4E2D, 12, 12)));
    }

    #[test]
    fn dejavu_glyphs_fit_the_cell_when_installed() {
        if !std::path::Path::new(DEJAVU_MONO).exists() {
            return;
        }
        let mut f = Fallback {
            sources: vec![Source { path: DEJAVU_MONO.into(), face: 0, font: None, tried: false }],
            cache: HashMap::new(),
        };
        let m = f.get('Ж' as u32, 6, 12, 1).expect("DejaVu has Cyrillic");
        assert_eq!((m.w, m.h), (6, 12));
        assert!(m.a.iter().filter(|&&a| a > 128).count() > 10);
    }
}
