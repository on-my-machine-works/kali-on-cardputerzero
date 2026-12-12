//! A streaming sixel decoder: the bytes of `DCS q ... ST` go in as they come, and
//! the finished picture comes out as ARGB pixels (alpha 0 where nothing was drawn).

const MAX_W: usize = 4096;
const MAX_H: usize = 4096;
const MAX_PIXELS: usize = 4 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum St {
    Data,
    /// `#` colour: select, or define and select.
    Color,
    /// `!` repeat count.
    Repeat,
    /// `"` raster attributes: aspect ratio and size.
    Raster,
}

pub struct Sixel {
    px: Vec<u32>,
    stride: usize,
    rows: usize,
    x: usize,
    y: usize,
    /// Right edge of everything drawn, and one past the lowest set pixel row.
    max_x: usize,
    max_y: usize,
    raster: (usize, usize),
    color: u32,
    pal: [u32; crate::term::PALETTE],
    repeat: usize,
    st: St,
    params: Vec<u32>,
    cur: Option<u32>,
}

/// Percentages (0..=100) to an opaque ARGB pixel.
fn pct_rgb(r: u32, g: u32, b: u32) -> u32 {
    let c = |v: u32| (v.min(100) * 255 + 50) / 100;
    0xFF00_0000 | c(r) << 16 | c(g) << 8 | c(b)
}

/// DEC HLS (hue 0 is blue, 120 red, 240 green; lightness and saturation in percent).
fn hls_rgb(h: u32, l: u32, s: u32) -> u32 {
    let h = ((h + 240) % 360) as f32;
    let (l, s) = (l.min(100) as f32 / 100.0, s.min(100) as f32 / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let v = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u32;
    0xFF00_0000 | v(r) << 16 | v(g) << 8 | v(b)
}

impl Sixel {
    pub fn new() -> Sixel {
        // The VT340's first 16 colours; the rest start black.
        const VT340: [(u32, u32, u32); 16] = [
            (0, 0, 0),
            (20, 20, 80),
            (80, 13, 13),
            (20, 80, 20),
            (80, 20, 80),
            (20, 80, 80),
            (80, 80, 20),
            (53, 53, 53),
            (26, 26, 26),
            (33, 33, 60),
            (60, 26, 26),
            (33, 60, 33),
            (60, 33, 60),
            (33, 60, 60),
            (60, 60, 33),
            (80, 80, 80),
        ];
        let mut pal = [0xFF00_0000; crate::term::PALETTE];
        for (p, &(r, g, b)) in pal.iter_mut().zip(VT340.iter()) {
            *p = pct_rgb(r, g, b);
        }
        Sixel {
            px: Vec::new(),
            stride: 0,
            rows: 0,
            x: 0,
            y: 0,
            max_x: 0,
            max_y: 0,
            raster: (0, 0),
            color: pal[0],
            pal,
            repeat: 1,
            st: St::Data,
            params: Vec::new(),
            cur: None,
        }
    }

    /// Room for pixel (`w` - 1, `h` - 1); false past the limits.
    fn reserve(&mut self, w: usize, h: usize) -> bool {
        if w > MAX_W || h > MAX_H {
            return false;
        }
        if w <= self.stride && h <= self.rows {
            return true;
        }
        let stride = if w > self.stride { w.max(self.stride * 2).min(MAX_W) } else { self.stride };
        let rows = if h > self.rows { h.max(self.rows * 2).min(MAX_H) } else { self.rows };
        if stride * rows > MAX_PIXELS {
            return false;
        }
        if stride != self.stride {
            let mut px = vec![0; stride * rows];
            for r in 0..self.rows {
                px[r * stride..r * stride + self.stride]
                    .copy_from_slice(&self.px[r * self.stride..(r + 1) * self.stride]);
            }
            self.px = px;
        } else {
            self.px.resize(stride * rows, 0);
        }
        self.stride = stride;
        self.rows = rows;
        true
    }

    fn end_params(&mut self) {
        if let Some(v) = self.cur.take() {
            self.params.push(v);
        }
        let p = std::mem::take(&mut self.params);
        match self.st {
            St::Color => {
                let idx = p.first().copied().unwrap_or(0) as usize & 0xFF;
                if p.len() >= 5 {
                    self.pal[idx] = match p[1] {
                        1 => hls_rgb(p[2], p[3], p[4]),
                        _ => pct_rgb(p[2], p[3], p[4]),
                    };
                }
                self.color = self.pal[idx];
            }
            St::Repeat => self.repeat = p.first().copied().unwrap_or(1).max(1) as usize,
            St::Raster => {
                if p.len() >= 4 {
                    let (w, h) = ((p[2] as usize).min(MAX_W), (p[3] as usize).min(MAX_H));
                    self.raster = (w, h);
                    self.reserve(w, h);
                }
            }
            St::Data => {}
        }
        self.params = p;
        self.params.clear();
        self.st = St::Data;
    }

    fn sixel(&mut self, bits: u8) {
        let n = std::mem::replace(&mut self.repeat, 1);
        let x_end = (self.x + n).min(MAX_W);
        if bits != 0 && self.reserve(x_end, self.y + 6) {
            for b in 0..6 {
                if bits & (1 << b) == 0 {
                    continue;
                }
                let row = (self.y + b) * self.stride;
                self.px[row + self.x..row + x_end].fill(self.color);
                self.max_y = self.max_y.max(self.y + b + 1);
            }
        }
        self.x = x_end;
        self.max_x = self.max_x.max(x_end);
    }

    pub fn feed(&mut self, data: &[u8]) {
        for &b in data {
            if self.st != St::Data {
                match b {
                    b'0'..=b'9' => {
                        let v = self
                            .cur
                            .unwrap_or(0)
                            .saturating_mul(10)
                            .saturating_add((b - b'0') as u32);
                        self.cur = Some(v.min(1 << 20));
                        continue;
                    }
                    b';' => {
                        self.params.push(self.cur.take().unwrap_or(0));
                        continue;
                    }
                    _ => self.end_params(),
                }
            }
            match b {
                b'#' => self.st = St::Color,
                b'!' => self.st = St::Repeat,
                b'"' => self.st = St::Raster,
                b'$' => self.x = 0,
                b'-' => {
                    self.x = 0;
                    self.y = (self.y + 6).min(MAX_H);
                }
                b'?'..=b'~' => self.sixel(b - b'?'),
                _ => {}
            }
        }
    }

    /// The picture: width, height and ARGB pixels, row by row. `None` when nothing
    /// was drawn.
    pub fn finish(mut self) -> Option<(usize, usize, Vec<u32>)> {
        if self.st != St::Data {
            self.end_params();
        }
        let w = self.raster.0.max(self.max_x);
        let h = self.raster.1.max(self.max_y);
        if w == 0 || h == 0 || !self.reserve(w, h) {
            return None;
        }
        let mut out = Vec::with_capacity(w * h);
        for r in 0..h {
            out.extend_from_slice(&self.px[r * self.stride..r * self.stride + w]);
        }
        Some((w, h, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_bands_colours_and_repeats() {
        let mut s = Sixel::new();
        // A red 2x6 block, then a 3-wide green row below it.
        s.feed(b"\"1;1;4;7#1;2;100;0;0#1!2~-#2;2;0;100;0!3@");
        let (w, h, px) = s.finish().unwrap();
        assert_eq!((w, h), (4, 7));
        assert_eq!(px[0], 0xFFFF_0000);
        assert_eq!(px[5 * 4 + 1], 0xFFFF_0000);
        assert_eq!(px[5 * 4 + 2], 0);
        // `@` is bit 0: the top row of the second band.
        assert_eq!(&px[6 * 4..6 * 4 + 4], &[0xFF00_FF00, 0xFF00_FF00, 0xFF00_FF00, 0]);
    }

    #[test]
    fn grows_without_raster_attributes() {
        let mut s = Sixel::new();
        s.feed(b"#0;2;0;0;100");
        s.feed(b"??~$-~");
        let (w, h, px) = s.finish().unwrap();
        assert_eq!((w, h), (3, 12));
        assert_eq!(px[2], 0xFF00_00FF);
        assert_eq!(px[6 * 3], 0xFF00_00FF);
        assert_eq!(px[0], 0);
    }

    #[test]
    fn hls_hue_starts_at_blue() {
        assert_eq!(hls_rgb(0, 50, 100), 0xFF00_00FF);
        assert_eq!(hls_rgb(120, 50, 100), 0xFFFF_0000);
    }

    #[test]
    fn huge_sizes_are_refused() {
        let mut s = Sixel::new();
        s.feed(b"!999999~");
        assert!(s.finish().is_some_and(|(w, _, _)| w <= MAX_W));
        let mut s = Sixel::new();
        s.feed(b"\"1;1;99999;99999");
        assert!(s.finish().is_none());
    }
}
