//! Hijacking & scaling hosted Wayland apps (such as `256x144` Flipper Catalogue
//! `.AppImage` bundles) onto CardputerZero's `320x170` RGB565 panel.
//!
//! Supports four runtime-selectable modes persisted in `~/.config/flipctl/app_scale`
//! (`Menu -> Settings -> Display & Sound -> App Scaling`):
//! - `Reflow` *(default)*: detects monochrome `256x144` Flipper UI frames (`StatusBar`,
//!   content rows/frames/gauges, and 5-slot `SoftBar`), rearranges all chrome & widgets
//!   onto `320x170` at **100% `1:1` unscaled bitmap-font sharpness**, rebuilds the 5
//!   bottom softkeys as `52x14px` chamfered tabs directly above physical keys `4..8`
//!   (`X = 48, 104, 160, 216, 272`), and re-skins monochrome frames into the active
//!   `Kali Dark` / `OG Flipper` / `Flipper Mono` / `Catppuccin Mocha` theme!
//!   Automatically falls back to `Fill` for full-color games/video like `Doom`.
//! - `Fill`: stretches landscape apps edge-to-edge across `320x170` via a sharp
//!   subpixel-area coverage filter in original colours.
//! - `Fit`: preserves exact source aspect ratio (`16:9` -> `302x170` centred).
//! - `Pixel1x`: renders unscaled `1:1` pixels centred on the panel.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::pixel::Gray8;
use crate::theme::Palette;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum AppScaleMode {
    #[default]
    Reflow = 0,
    Fill = 1,
    Fit = 2,
    Pixel1x = 3,
}

impl AppScaleMode {
    pub const ALL: [Self; 4] = [Self::Reflow, Self::Fill, Self::Fit, Self::Pixel1x];

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Fill,
            2 => Self::Fit,
            3 => Self::Pixel1x,
            _ => Self::Reflow,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reflow" | "ui-reflow" | "hijack" | "smart" | "auto" => Some(Self::Reflow),
            "fill" | "stretch" | "full" => Some(Self::Fill),
            "fit" | "aspect" | "16:9" => Some(Self::Fit),
            "1:1" | "1x" | "pixel" | "center" | "centre" => Some(Self::Pixel1x),
            _ => None,
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Reflow => "reflow",
            Self::Fill => "fill",
            Self::Fit => "fit",
            Self::Pixel1x => "1:1",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Reflow => "UI Reflow",
            Self::Fill => "Fill Screen",
            Self::Fit => "Fit Aspect",
            Self::Pixel1x => "Pixel 1:1",
        }
    }

    pub const fn step(self, right: bool) -> Self {
        let idx = self as usize;
        let next = if right { (idx + 1) % 4 } else { (idx + 3) % 4 };
        Self::ALL[next]
    }
}

const UNLOADED: u8 = u8::MAX;
static MODE: AtomicU8 = AtomicU8::new(UNLOADED);

/// Load persisted scaling mode from disk (or `FLIPCTL_APP_SCALE` env override).
pub fn load_mode() -> AppScaleMode {
    if let Ok(env_val) = std::env::var("FLIPCTL_APP_SCALE") {
        if let Some(m) = AppScaleMode::parse(&env_val) {
            MODE.store(m as u8, Ordering::Relaxed);
            return m;
        }
    }
    if let Some(text) = crate::xdg::read_pref("app_scale") {
        if let Some(m) = AppScaleMode::parse(&text) {
            MODE.store(m as u8, Ordering::Relaxed);
            return m;
        }
    }
    if let Ok(text) = std::fs::read_to_string(crate::xdg::czctl_runtime_dir().join("app_scale")) {
        if let Some(m) = AppScaleMode::parse(&text) {
            MODE.store(m as u8, Ordering::Relaxed);
            return m;
        }
    }
    let default = AppScaleMode::Reflow;
    MODE.store(default as u8, Ordering::Relaxed);
    default
}

/// Fast atomic read of the active scaling mode (lazy-loading from disk on first call).
pub fn current_mode() -> AppScaleMode {
    let raw = MODE.load(Ordering::Relaxed);
    if raw == UNLOADED {
        load_mode()
    } else {
        AppScaleMode::from_u8(raw)
    }
}

pub fn save_mode(mode: AppScaleMode) {
    MODE.store(mode as u8, Ordering::Relaxed);
    let body = format!("{}\n", mode.slug());
    if crate::xdg::write_pref("app_scale", &body).is_err() {
        let _ = std::fs::write(crate::xdg::czctl_runtime_dir().join("app_scale"), &body);
    }
}

pub fn step_and_save_mode(right: bool) -> AppScaleMode {
    let next = current_mode().step(right);
    save_mode(next);
    next
}

pub fn status_text() -> String {
    format!("< {} >", current_mode().label())
}

/// Compute target `(w, h, ox, oy)` inside `(dw, dh)` for linear scaling modes.
fn target_box(sw: u32, sh: u32, dw: u32, dh: u32, mode: AppScaleMode) -> (u32, u32, u32, u32) {
    match mode {
        AppScaleMode::Reflow | AppScaleMode::Fill if sw >= sh => (dw, dh, 0, 0),
        AppScaleMode::Pixel1x if sw <= dw && sh <= dh => (sw, sh, (dw - sw) / 2, (dh - sh) / 2),
        _ => {
            let (w, h) = if sw * dh > dw * sh {
                (dw, (sh * dw / sw).max(1))
            } else {
                ((sw * dh / sh).max(1), dh)
            };
            (w, h, (dw - w) / 2, (dh - h) / 2)
        }
    }
}

/// Turn a `sw` by `sh` capture a quarter turn into RGB565 on the panel without resampling.
pub fn turn_from_xrgb(
    src: &[u8],
    stride: u32,
    bgr: bool,
    sw: u32,
    sh: u32,
    dst: &mut [Gray8],
    left: bool,
) {
    let (dw, dh) = (sh, sw);
    if sw == 0 || sh == 0 || dst.len() < (dw * dh) as usize || src.len() < (stride * sh) as usize {
        return;
    }
    dst[..(dw * dh) as usize].fill(Gray8::ground());

    for y in 0..sh {
        let row = (y * stride) as usize;
        for x in 0..sw {
            let p = row + (x * 4) as usize;
            let (r, g, b) = if bgr {
                (src[p + 2], src[p + 1], src[p])
            } else {
                (src[p], src[p + 1], src[p + 2])
            };
            let (dx, dy) = if left { (y, dh - 1 - x) } else { (dw - 1 - y, x) };
            dst[(dy * dw + dx) as usize] = Gray8::from_rgb(r, g, b);
        }
    }
}

/// Scale `src` to fit `(dw, dh)` keeping aspect ratio (`Fit`), used by unit tests & thumbnails.
pub fn fit(src: &[Gray8], sw: u32, sh: u32, dst: &mut [Gray8], dw: u32, dh: u32) {
    scale_gray8(src, sw, sh, dst, dw, dh, AppScaleMode::Fit);
}

/// Scale `src` (`Gray8` RGB565) into `dst` according to `mode`.
pub fn scale_gray8(
    src: &[Gray8],
    sw: u32,
    sh: u32,
    dst: &mut [Gray8],
    dw: u32,
    dh: u32,
    mode: AppScaleMode,
) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    if src.len() < (sw * sh) as usize || dst.len() < (dw * dh) as usize {
        return;
    }
    if mode == AppScaleMode::Reflow {
        let pal = crate::theme_choice::current().palette();
        if try_reflow_gray8(src, sw, sh, dst, dw, dh, &pal) {
            return;
        }
    }

    let (w, h, ox, oy) = target_box(sw, sh, dw, dh, mode);
    if w == sw && h == sh {
        for y in 0..h {
            let srow = (y * sw) as usize;
            let drow = ((oy + y) * dw + ox) as usize;
            dst[drow..drow + w as usize].copy_from_slice(&src[srow..srow + w as usize]);
        }
        return;
    }

    if sw > w || sh > h {
        for y in 0..h {
            let y0 = y * sh / h;
            let y1 = (((y + 1) * sh / h).max(y0 + 1)).min(sh);
            for x in 0..w {
                let x0 = x * sw / w;
                let x1 = (((x + 1) * sw / w).max(x0 + 1)).min(sw);
                let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
                for sy in y0..y1 {
                    let row = (sy * sw) as usize;
                    for sx in x0..x1 {
                        let (r, g, b) = src[row + sx as usize].to_rgb8();
                        sr += u32::from(r);
                        sg += u32::from(g);
                        sb += u32::from(b);
                        n += 1;
                    }
                }
                let d = n.max(1);
                dst[((oy + y) * dw + ox + x) as usize] =
                    Gray8::from_rgb((sr / d) as u8, (sg / d) as u8, (sb / d) as u8);
            }
        }
        return;
    }

    const Q8: u32 = 1 << 8;
    let x_spans: Vec<(usize, usize, u32)> = (0..w).map(|x| subpixel_span(x, sw, w)).collect();

    for y in 0..h {
        let (iy0, iy1, wy0) = subpixel_span(y, sh, h);
        let wy1 = Q8 - wy0;
        let r0 = iy0 * sw as usize;
        let r1 = iy1 * sw as usize;
        let drow = ((oy + y) * dw + ox) as usize;

        for (x, &(ix0, ix1, wx0)) in x_spans.iter().enumerate() {
            if wx0 == Q8 && wy0 == Q8 {
                dst[drow + x] = src[r0 + ix0];
                continue;
            }
            let wx1 = Q8 - wx0;
            let (r00, g00, b00) = src[r0 + ix0].to_rgb8();
            let (r10, g10, b10) = src[r0 + ix1].to_rgb8();
            let (r01, g01, b01) = src[r1 + ix0].to_rgb8();
            let (r11, g11, b11) = src[r1 + ix1].to_rgb8();

            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let r = (u32::from(r00) * w00
                + u32::from(r10) * w10
                + u32::from(r01) * w01
                + u32::from(r11) * w11
                + 32768)
                >> 16;
            let g = (u32::from(g00) * w00
                + u32::from(g10) * w10
                + u32::from(g01) * w01
                + u32::from(g11) * w11
                + 32768)
                >> 16;
            let b = (u32::from(b00) * w00
                + u32::from(b10) * w10
                + u32::from(b01) * w01
                + u32::from(b11) * w11
                + 32768)
                >> 16;
            dst[drow + x] = Gray8::from_rgb(r as u8, g as u8, b as u8);
        }
    }
}

/// Scale a 32-bit Wayland shm capture straight into RGB565 (rotating first when `turn` is set).
#[allow(clippy::too_many_arguments)]
pub fn fit_from_xrgb(
    src: &[u8],
    stride: u32,
    bgr: bool,
    sw: u32,
    sh: u32,
    dst: &mut [Gray8],
    dw: u32,
    dh: u32,
    turn: Option<bool>,
) {
    if let Some(left) = turn {
        if sw == 0
            || sh == 0
            || dw == 0
            || dh == 0
            || dst.len() < (dw * dh) as usize
            || src.len() < (stride * sh) as usize
        {
            return;
        }
        let (turned_w, turned_h) = (sh, sw);
        let (w, h) = if turned_w * dh > dw * turned_h {
            (dw, (turned_h * dw / turned_w).max(1))
        } else {
            ((turned_w * dh / turned_h).max(1), dh)
        };
        let (ox, oy) = ((dw - w) / 2, (dh - h) / 2);
        let sample = |ix: u32, iy: u32| -> (u32, u32) {
            if left {
                (sw - 1 - iy, ix)
            } else {
                (iy, sh - 1 - ix)
            }
        };
        for y in 0..h {
            let y0 = y * turned_h / h;
            let y1 = (((y + 1) * turned_h / h).max(y0 + 1)).min(turned_h);
            for x in 0..w {
                let x0 = x * turned_w / w;
                let x1 = (((x + 1) * turned_w / w).max(x0 + 1)).min(turned_w);
                let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
                for ty in y0..y1 {
                    for tx in x0..x1 {
                        let (sx, sy) = sample(tx, ty);
                        let p = (sy * stride + sx * 4) as usize;
                        let (r, g, b) = if bgr {
                            (u32::from(src[p + 2]), u32::from(src[p + 1]), u32::from(src[p]))
                        } else {
                            (u32::from(src[p]), u32::from(src[p + 1]), u32::from(src[p + 2]))
                        };
                        sr += r;
                        sg += g;
                        sb += b;
                        n += 1;
                    }
                }
                let d = n.max(1);
                dst[((oy + y) * dw + ox + x) as usize] =
                    Gray8::from_rgb((sr / d) as u8, (sg / d) as u8, (sb / d) as u8);
            }
        }
        return;
    }
    let mode = if sw >= 64 && sh >= 64 { current_mode() } else { AppScaleMode::Fit };
    scale_from_xrgb(src, stride, bgr, sw, sh, dst, dw, dh, mode);
}

/// Detect whether a `256x144` XRGB/XBGR Wayland frame is currently displaying
/// upstream Flipper One's `TextInputBody` on-screen virtual keyboard (`StatusBar` +
/// centred field + 3-sided container border + 3 stacked rows of 11–13 `KeyCap` cells).
pub fn detect_upstream_vkb_xrgb(src: &[u8], stride: u32, bgr: bool, sw: u32, sh: u32) -> bool {
    if sw as usize != SRC_W || sh as usize != SRC_H || src.len() < (stride * sh) as usize {
        return false;
    }
    let px_g = |x: usize, y: usize| -> Option<u8> {
        let p = y * stride as usize + x * 4;
        let (r, g, b) =
            if bgr { (src[p + 2], src[p + 1], src[p]) } else { (src[p], src[p + 1], src[p + 2]) };
        if r.max(g).max(b) - r.min(g).min(b) > 8 {
            None
        } else {
            Some(g)
        }
    };

    // 1. Top 13px inverted StatusBar.
    for y in 0..BAR_H {
        if px_g(128, y).is_none_or(|g| g >= 80) {
            return false;
        }
    }

    // 2. Upper title + field band (`y = 16..68`) is predominantly light/tinted ground (`>= 75%`
    //    with `g >= 175`, allowing both `255` white canvas and wide `~196` grey input pills).
    let mut light_top = 0usize;
    let mut total_top = 0usize;
    for y in (16..68).step_by(2) {
        for x in (8..SRC_W - 8).step_by(4) {
            let Some(g) = px_g(x, y) else { return false };
            total_top += 1;
            if g >= 175 {
                light_top += 1;
            }
        }
    }
    if light_top * 4 < total_top * 3 {
        return false;
    }

    // 3. 3-sided black `kb_container` horizontal top edge at some `cy in 52..86`.
    let container_cy = (52..86usize)
        .find(|&y| (8..SRC_W - 8).filter(|&x| px_g(x, y).is_some_and(|g| g < 60)).count() >= 175);
    let Some(cy) = container_cy else {
        return false;
    };

    // 4. Keycap grid below `cy`: >= 24 scanlines each crossing >= 18 horizontal cell edges
    //    (unselected upstream `KeyCap` borders use subtle `divider` grey, ~18-28 luma delta).
    let mut keycap_scanlines = 0usize;
    for y in (cy + 3)..128 {
        let mut edges = 0usize;
        let mut prev = match px_g(6, y) {
            Some(g) => g,
            None => return false,
        };
        for x in 7..SRC_W - 6 {
            let Some(g) = px_g(x, y) else { return false };
            if g.abs_diff(prev) >= 14 {
                edges += 1;
            }
            prev = g;
        }
        if edges >= 18 {
            keycap_scanlines += 1;
        }
    }
    keycap_scanlines >= 24
}

/// Scale a 32-bit capture straight into RGB565 according to `mode`.
#[allow(clippy::too_many_arguments)]
pub fn scale_from_xrgb(
    src: &[u8],
    stride: u32,
    bgr: bool,
    sw: u32,
    sh: u32,
    dst: &mut [Gray8],
    dw: u32,
    dh: u32,
    mode: AppScaleMode,
) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || dst.len() < (dw * dh) as usize {
        return;
    }
    if src.len() < (stride * sh) as usize {
        return;
    }

    #[inline(always)]
    fn unpack(src: &[u8], p: usize, bgr: bool) -> (u32, u32, u32) {
        let (first, third) = (u32::from(src[p]), u32::from(src[p + 2]));
        if bgr {
            (third, u32::from(src[p + 1]), first)
        } else {
            (first, u32::from(src[p + 1]), third)
        }
    }

    if mode == AppScaleMode::Reflow {
        let pal = crate::theme_choice::current().palette();
        if try_reflow_xrgb(src, stride, bgr, sw, sh, dst, dw, dh, &pal) {
            return;
        }
    }

    let (w, h, ox, oy) = target_box(sw, sh, dw, dh, mode);

    if w == sw && h == sh {
        for y in 0..h {
            let srow = (y * stride) as usize;
            let drow = ((oy + y) * dw + ox) as usize;
            for x in 0..w as usize {
                let (r, g, b) = unpack(src, srow + x * 4, bgr);
                dst[drow + x] = Gray8::from_rgb(r as u8, g as u8, b as u8);
            }
        }
        return;
    }

    if sw > w || sh > h {
        for y in 0..h {
            let y0 = y * sh / h;
            let y1 = (((y + 1) * sh / h).max(y0 + 1)).min(sh);
            for x in 0..w {
                let x0 = x * sw / w;
                let x1 = (((x + 1) * sw / w).max(x0 + 1)).min(sw);
                let (mut sr, mut sg, mut sb, mut n) = (0u32, 0u32, 0u32, 0u32);
                for sy in y0..y1 {
                    let row = (sy * stride) as usize;
                    for sx in x0..x1 {
                        let (r, g, b) = unpack(src, row + (sx * 4) as usize, bgr);
                        sr += r;
                        sg += g;
                        sb += b;
                        n += 1;
                    }
                }
                let d = n.max(1);
                dst[((oy + y) * dw + ox + x) as usize] =
                    Gray8::from_rgb((sr / d) as u8, (sg / d) as u8, (sb / d) as u8);
            }
        }
        return;
    }

    const Q8: u32 = 1 << 8;
    let x_spans: Vec<(usize, usize, u32)> = (0..w)
        .map(|x| {
            let (ix0, ix1, wx0) = subpixel_span(x, sw, w);
            (ix0 * 4, ix1 * 4, wx0)
        })
        .collect();

    for y in 0..h {
        let (iy0, iy1, wy0) = subpixel_span(y, sh, h);
        let wy1 = Q8 - wy0;
        let r0 = iy0 * stride as usize;
        let r1 = iy1 * stride as usize;
        let drow = ((oy + y) * dw + ox) as usize;

        for (x, &(px0, px1, wx0)) in x_spans.iter().enumerate() {
            if wx0 == Q8 && wy0 == Q8 {
                let (r, g, b) = unpack(src, r0 + px0, bgr);
                dst[drow + x] = Gray8::from_rgb(r as u8, g as u8, b as u8);
                continue;
            }
            let wx1 = Q8 - wx0;
            let (r00, g00, b00) = unpack(src, r0 + px0, bgr);
            let (r10, g10, b10) = unpack(src, r0 + px1, bgr);
            let (r01, g01, b01) = unpack(src, r1 + px0, bgr);
            let (r11, g11, b11) = unpack(src, r1 + px1, bgr);

            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let r = (r00 * w00 + r10 * w10 + r01 * w01 + r11 * w11 + 32768) >> 16;
            let g = (g00 * w00 + g10 * w10 + g01 * w01 + g11 * w11 + 32768) >> 16;
            let b = (b00 * w00 + b10 * w10 + b01 * w01 + b11 * w11 + 32768) >> 16;
            dst[drow + x] = Gray8::from_rgb(r as u8, g as u8, b as u8);
        }
    }
}

#[inline]
fn subpixel_span(d: u32, src_len: u32, dst_len: u32) -> (usize, usize, u32) {
    let a = u64::from(d) * u64::from(src_len);
    let b = u64::from(d + 1) * u64::from(src_len);
    let dl = u64::from(dst_len);
    let i0 = (a / dl) as usize;
    let boundary = ((i0 + 1) as u64) * dl;
    if b <= boundary || i0 + 1 >= src_len as usize {
        (i0, i0, 1 << 8)
    } else {
        let cov0 = boundary - a;
        let w0 = (((cov0 << 8) + u64::from(src_len) / 2) / u64::from(src_len)).min(1 << 8) as u32;
        (i0, i0 + 1, w0)
    }
}

// ============================================================================
// Smart UI Reflow & Theme Hijack Engine (`256x144` Flipper UI -> `320x170`)
// ============================================================================

const SRC_W: usize = 256; // not-a-panel-dimension: upstream Flipper bundle width
const SRC_H: usize = 144; // not-a-panel-dimension: upstream Flipper bundle height
const BAR_H: usize = 13;
const BTN_H: usize = 14;
const SRC_BODY_Y0: usize = BAR_H;
const SRC_BODY_Y1: usize = SRC_H - BTN_H; // 130

#[inline]
fn blend_rgb(c0: (u8, u8, u8), c1: (u8, u8, u8), t: u8) -> Gray8 {
    let t = u32::from(t);
    let inv = 255 - t;
    let r = (u32::from(c0.0) * inv + u32::from(c1.0) * t + 127) / 255;
    let g = (u32::from(c0.1) * inv + u32::from(c1.1) * t + 127) / 255;
    let b = (u32::from(c0.2) * inv + u32::from(c1.2) * t + 127) / 255;
    Gray8::from_rgb(r as u8, g as u8, b as u8)
}

#[allow(clippy::too_many_arguments)]
fn try_reflow_xrgb(
    src: &[u8],
    stride: u32,
    bgr: bool,
    sw: u32,
    sh: u32,
    dst: &mut [Gray8],
    dw: u32,
    dh: u32,
    pal: &Palette,
) -> bool {
    if sw as usize != SRC_W
        || sh as usize != SRC_H
        || dw != u32::from(crate::PANEL_W)
        || dh != u32::from(crate::PANEL_H)
    {
        return false;
    }

    let mut luma = [0u8; SRC_W * SRC_H];
    for y in 0..SRC_H {
        let row = y * stride as usize;
        for x in 0..SRC_W {
            let p = row + x * 4;
            let (r, g, b) = if bgr {
                (src[p + 2], src[p + 1], src[p])
            } else {
                (src[p], src[p + 1], src[p + 2])
            };
            // Colour games/video (`Doom`, `FPV`, `Video Player`) have chromatic pixels;
            // leave them untouched in `Fill` RGB mode instead of reflowing UI chrome.
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            if max_c - min_c > 8 {
                return false;
            }
            luma[y * SRC_W + x] = g;
        }
    }
    reflow_monochrome_ui(&luma, dst, dw as usize, dh as usize, pal)
}

fn try_reflow_gray8(
    src: &[Gray8],
    sw: u32,
    sh: u32,
    dst: &mut [Gray8],
    dw: u32,
    dh: u32,
    pal: &Palette,
) -> bool {
    if sw as usize != SRC_W
        || sh as usize != SRC_H
        || dw != u32::from(crate::PANEL_W)
        || dh != u32::from(crate::PANEL_H)
    {
        return false;
    }
    let mut luma = [0u8; SRC_W * SRC_H];
    for (i, px) in src[..SRC_W * SRC_H].iter().enumerate() {
        let (r, g, b) = px.to_rgb8();
        if r.max(g).max(b) - r.min(g).min(b) > 12 {
            return false;
        }
        luma[i] = g;
    }
    reflow_monochrome_ui(&luma, dst, dw as usize, dh as usize, pal)
}

fn reflow_monochrome_ui(
    luma: &[u8; SRC_W * SRC_H],
    dst: &mut [Gray8],
    dw: usize,
    dh: usize,
    pal: &Palette,
) -> bool {
    // Reject unrendered all-dark startup buffers (`luma < 32` everywhere) so an empty
    // `#000000` compositor output is never inverted into a bright white `256x131` splash box!
    if luma.iter().all(|&g| g < 32) {
        return false;
    }

    let extra_w = dw - SRC_W; // +64 px
    let canvas = Gray8::from_rgb(pal.white.0, pal.white.1, pal.white.2);
    dst[..dw * dh].fill(canvas);

    let inverted_bar = (0..BAR_H).all(|y| luma[y * SRC_W + 128] < 80);

    // Check for standard 5-slot Flipper `SoftBar` chrome:
    // 1. Four 4px light-canvas gaps (`48..52`, `100..104`, `152..156`, `204..208`) at `y = 130..144`.
    // 2. Every slot (`0..5`) that carries dark ink (`luma < 140`) must have a genuine `48x14`
    //    `SoftButton` top border across `sx0 + 4..sx0 + 44` at `sy = 130` with light canvas
    //    immediately above it at `sy = 129` (so narrow virtual-keyboard corner tabs like
    //    `Browser`'s `[123]`/`[Bksp]` are never mistaken for 5-slot softkeys).
    let gaps_clear = [48usize, 100, 152, 204].into_iter().all(|gap_x| {
        (SRC_BODY_Y1..SRC_H).all(|sy| (gap_x..gap_x + 4).all(|sx| luma[sy * SRC_W + sx] >= 180))
    });
    let slots_valid = (0..5usize).all(|slot| {
        let sx0 = slot * 52;
        let has_ink =
            (SRC_BODY_Y1..SRC_H).any(|sy| (sx0..sx0 + 48).any(|sx| luma[sy * SRC_W + sx] < 140));
        if !has_ink {
            return true;
        }
        let top_ok = (sx0 + 4..sx0 + 44).all(|sx| luma[SRC_BODY_Y1 * SRC_W + sx] < 210);
        let above_ok = (sx0 + 4..sx0 + 44).all(|sx| luma[(SRC_BODY_Y1 - 1) * SRC_W + sx] >= 180);
        top_ok && above_ok
    });
    let has_softbar = gaps_clear && slots_valid;

    // Continuous-tone greyscale scenes/photographs (such as `Tone Lab`'s Doom frame,
    // where >10% of pixels sit in mid-tone shades `64..=180`) preserve true greyscale
    // polarity `(g, g, g)` instead of turning into a photo-negative under dark themes.
    let mid_tones = luma.iter().filter(|&&g| (64..=180).contains(&g)).count();
    let continuous_tone = mid_tones > (SRC_W * SRC_H) / 10;

    // Monochrome screens without standard 5-slot softkeys (such as custom keyboards,
    // full-screen views, or splash pages) render at crisp 1:1 unscaled pixel sharpness
    // instead of falling back to blurry 1.25x Fill stretch.
    if !has_softbar {
        let ox = extra_w / 2;
        let map_body_px = |g: u8| -> Gray8 {
            if continuous_tone {
                Gray8::from_rgb(g, g, g)
            } else {
                blend_rgb(pal.black, pal.white, g)
            }
        };
        if inverted_bar && !continuous_tone {
            paint_reflow_statusbar(luma, dst, dw, extra_w, true, pal);
            let rem_src_h = SRC_H - BAR_H; // 131
            let rem_dst_h = dh - BAR_H; // 157
            let oy = BAR_H + (rem_dst_h - rem_src_h) / 2;
            for ry in 0..rem_src_h {
                let srow = (BAR_H + ry) * SRC_W;
                let drow = (oy + ry) * dw + ox;
                for sx in 0..SRC_W {
                    dst[drow + sx] = map_body_px(luma[srow + sx]);
                }
            }
        } else {
            let oy = (dh - SRC_H) / 2;
            for sy in 0..SRC_H {
                let srow = sy * SRC_W;
                let drow = (oy + sy) * dw + ox;
                for sx in 0..SRC_W {
                    dst[drow + sx] = map_body_px(luma[srow + sx]);
                }
            }
        }
        return true;
    }

    let dst_body_y1 = dh - BTN_H; // 156
    let dst_body_h = dst_body_y1 - SRC_BODY_Y0; // 143
    let src_body_h = SRC_BODY_Y1 - SRC_BODY_Y0; // 117
    let extra_h = dst_body_h - src_body_h; // +26 px

    // 1. Top StatusBar (`y = 0..13` -> `dy = 0..13`, 1:1 crisp icons & battery!).
    paint_reflow_statusbar(luma, dst, dw, extra_w, inverted_bar, pal);

    // 2. Middle Content Body (`sy = 13..130` -> `dy = 13..156`, 1:1 glyphs & borders!).
    // First reflow every source row `sy in 13..130` horizontally from `256 -> 320`
    // in column-coherent horizontal bands so vertical borders, frames, scrollbars,
    // and gauges never tear.
    let mut body_rows = vec![[canvas; crate::PANEL_W as usize]; src_body_h];
    let mut is_sep_row = [false; SRC_BODY_Y1 - SRC_BODY_Y0];
    for (idx, sy) in (SRC_BODY_Y0..SRC_BODY_Y1).enumerate() {
        let ref_v = luma[sy * SRC_W + 128];
        // A separator row is uniform across the content area (`0..248`, ignoring the
        // optional 3px dotted scrollbar gutter at `251..254`).
        is_sep_row[idx] = ref_v >= 180 && (0..248).all(|x| luma[sy * SRC_W + x] == ref_v);
    }

    let mut b0 = 0usize;
    while b0 < src_body_h {
        if is_sep_row[b0] {
            reflow_band_horizontal(
                luma,
                SRC_BODY_Y0 + b0,
                SRC_BODY_Y0 + b0 + 1,
                &mut body_rows[b0..b0 + 1],
                pal,
            );
            b0 += 1;
            continue;
        }
        let mut b1 = b0 + 1;
        while b1 < src_body_h && !is_sep_row[b1] {
            b1 += 1;
        }
        reflow_band_horizontal(
            luma,
            SRC_BODY_Y0 + b0,
            SRC_BODY_Y0 + b1,
            &mut body_rows[b0..b1],
            pal,
        );
        b0 = b1;
    }

    // Distribute `+26` vertical pixels ONLY into pure canvas whitespace rows (`x = 6..248`
    // all `>= 245` AND `body_rows[r] == body_rows[r + 1]` across all `320` columns), so
    // vertical glyph stems (`"City"`, `"London"`), tinted chips (`229`), banners (`217`),
    // chamfers, and dotted scrollbars NEVER stretch vertically!
    let is_v_stretch_row = |r: usize| -> bool {
        let sy = SRC_BODY_Y0 + r;
        (6..248).all(|x| luma[sy * SRC_W + x] >= 245)
    };
    let mut v_runs: Vec<(usize, usize)> = Vec::new(); // (row_index, run_len)
    let mut r = 0usize;
    while r + 1 < src_body_h {
        if is_v_stretch_row(r) && is_v_stretch_row(r + 1) && body_rows[r] == body_rows[r + 1] {
            let start = r;
            while r + 1 < src_body_h && is_v_stretch_row(r + 1) && body_rows[r] == body_rows[r + 1]
            {
                r += 1;
            }
            v_runs.push((start, r - start + 1));
        }
        r += 1;
    }

    let mut row_repeats = vec![1usize; src_body_h];
    if v_runs.is_empty() {
        // Dense full-height frame: pad evenly top (+13) and bottom (+13).
        let top_pad = extra_h / 2;
        for (i, row) in body_rows.iter().enumerate() {
            let dy = SRC_BODY_Y0 + top_pad + i;
            dst[dy * dw..dy * dw + dw].copy_from_slice(&row[..dw]);
        }
    } else {
        // Give inter-row whitespace gaps up to +3px extra breathing room first, then
        // pour the remaining vertical space into the largest stretchable span (either
        // the bottom canvas area on `DetailBody`, or the interior of `CanvasBody`'s
        // outer `round_frame` so bordered canvases expand cleanly to the bottom!).
        let mut rem = extra_h;
        let largest_idx = v_runs
            .iter()
            .enumerate()
            .max_by_key(|(_, (_, len))| *len)
            .map(|(idx, _)| idx)
            .unwrap_or(0);

        for (idx, &(start, _len)) in v_runs.iter().enumerate() {
            if idx == largest_idx {
                continue;
            }
            let add = rem.min(3);
            row_repeats[start] += add;
            rem -= add;
        }
        row_repeats[v_runs[largest_idx].0] += rem;

        let mut dy = SRC_BODY_Y0;
        for (i, row) in body_rows.iter().enumerate() {
            for _ in 0..row_repeats[i] {
                if dy < dst_body_y1 {
                    dst[dy * dw..dy * dw + dw].copy_from_slice(&row[..dw]);
                    dy += 1;
                }
            }
        }
    }

    // 3. Bottom 5-Slot SoftBar (`sy = 130..144` -> `dy = 156..170`):
    // Lift each `48x14` slot (`sx = 0, 52, 104, 156, 208`) and rebuild it as a crisp
    // `52x14` chamfered CardputerZero tab at `dx = 22, 78, 134, 190, 246` (centres
    // `48, 104, 160, 216, 272` right over physical keys `4, 5, 6, 7, 8`!).
    for slot in 0..5usize {
        let sx0 = slot * 52;
        let dx0 = crate::layout::soft_slot_x(slot) as usize; // 22, 78, 134, 190, 246
        let top_dark =
            (sx0 + 6..sx0 + 42).filter(|&sx| luma[SRC_BODY_Y1 * SRC_W + sx] < 200).count();
        if top_dark < 20 {
            continue; // Empty softkey slot: leave clean canvas!
        }

        // Row `sy = 132` (`rel_y = 2`) sits inside the button above the 7px label caps:
        // dark (< 128) means momentarily pressed/inverted; light means unpressed.
        let interior_sum: u32 =
            (sx0 + 6..sx0 + 42).map(|sx| u32::from(luma[(SRC_BODY_Y1 + 2) * SRC_W + sx])).sum();
        let pressed = interior_sum / 36 < 128;
        let border_avg: u32 =
            (sx0 + 6..sx0 + 42).map(|sx| u32::from(luma[SRC_BODY_Y1 * SRC_W + sx])).sum::<u32>()
                / 36;
        let disabled = !pressed && border_avg > 80;

        let (bg_rgb, edge_rgb, ink_rgb) = if pressed {
            (pal.press_bg, pal.press_bg, pal.press_fg)
        } else if disabled {
            (pal.disabled_bg, pal.divider, pal.disabled_fg)
        } else {
            (pal.soft_bg, pal.soft_edge, pal.black)
        };
        let bg_px = Gray8::from_rgb(bg_rgb.0, bg_rgb.1, bg_rgb.2);
        let edge_px = Gray8::from_rgb(edge_rgb.0, edge_rgb.1, edge_rgb.2);

        // Paint symmetric `52x14` 45-degree 3px chamfered tab (`SoftButton` geometry).
        const TAB_W: usize = 52;
        for ry in 0..BTN_H {
            let drow = (dst_body_y1 + ry) * dw + dx0;
            match ry {
                0 => {
                    for x in 3..TAB_W - 3 {
                        dst[drow + x] = edge_px;
                    }
                }
                1 => {
                    dst[drow + 2] = edge_px;
                    for x in 3..TAB_W - 3 {
                        dst[drow + x] = bg_px;
                    }
                    dst[drow + TAB_W - 3] = edge_px;
                }
                2 => {
                    dst[drow + 1] = edge_px;
                    for x in 2..TAB_W - 2 {
                        dst[drow + x] = bg_px;
                    }
                    dst[drow + TAB_W - 2] = edge_px;
                }
                _ => {
                    dst[drow] = edge_px;
                    for x in 1..TAB_W - 1 {
                        dst[drow + x] = bg_px;
                    }
                    dst[drow + TAB_W - 1] = edge_px;
                }
            }
        }

        // Blit the original `1:1` unscaled label/icon (`rel_x = 3..45`, `rel_y = 2..14`)
        // centred at `+2px` inside the `52x14` open-bottom tab (`48 + 4 = 52`).
        for ry in 2..BTN_H {
            let srow = (SRC_BODY_Y1 + ry) * SRC_W + sx0;
            let drow = (dst_body_y1 + ry) * dw + dx0;
            for rx in 3..45usize {
                let g = luma[srow + rx];
                let cov = if pressed { g } else { 255 - g };
                if cov > 12 {
                    dst[drow + rx + 2] = blend_rgb(bg_rgb, ink_rgb, cov);
                }
            }
        }
    }

    true
}

fn paint_reflow_statusbar(
    luma: &[u8; SRC_W * SRC_H],
    dst: &mut [Gray8],
    dw: usize,
    extra_w: usize,
    inverted_bar: bool,
    pal: &Palette,
) {
    for y in 0..BAR_H {
        let srow = y * SRC_W;
        let drow = y * dw;
        let map_px = |g: u8| -> Gray8 {
            if inverted_bar {
                blend_rgb(pal.bar_bg, pal.bar_fg, g)
            } else {
                blend_rgb(pal.black, pal.white, g)
            }
        };
        for x in 0..128 {
            dst[drow + x] = map_px(luma[srow + x]);
        }
        let mid = map_px(luma[srow + 128]);
        for x in 128..128 + extra_w {
            dst[drow + x] = mid;
        }
        for x in 128..SRC_W {
            dst[drow + x + extra_w] = map_px(luma[srow + x]);
        }
    }
}

/// Column statistics across `[y0..y1)`: `(dark_rows, max_consecutive_dark, mid_luma)`.
fn col_stats(luma: &[u8; SRC_W * SRC_H], x: usize, y0: usize, y1: usize) -> (usize, usize, u8) {
    let mut dark_rows = 0usize;
    let mut max_consec = 0usize;
    let mut cur = 0usize;
    let mid_luma = luma[((y0 + y1) / 2) * SRC_W + x];
    for y in y0..y1 {
        if luma[y * SRC_W + x] < 180 {
            dark_rows += 1;
            cur += 1;
            if cur > max_consec {
                max_consec = cur;
            }
        } else {
            cur = 0;
        }
    }
    (dark_rows, max_consec, mid_luma)
}

/// True when a uniform column run `(start, len)` in `[y0..y1)` is a horizontal spacer
/// (either pure light ground/chip fill, or a wide horizontal frame run carrying at most
/// a 1px top border and 2px `SelectorFrame` drop-shadow bottom border — never narrow
/// glyph strokes, icons, or vertical stems).
fn is_stretchable_spacer_run(
    luma: &[u8; SRC_W * SRC_H],
    start: usize,
    len: usize,
    y0: usize,
    y1: usize,
) -> bool {
    let band_h = y1 - y0;
    let (dark_rows, max_consec, _) = col_stats(luma, start, y0, y1);
    if dark_rows == 0 {
        return true;
    }
    if band_h <= 2 {
        return len >= 8;
    }
    len >= 12 && max_consec <= 2 && dark_rows <= 4 && dark_rows * 3 <= band_h
}

/// True when a uniform column run `(start, len)` in `[y0..y1)` is a solid dark filled
/// slider bar or pressed row (`DropLine` / `MenuLine` level fill).
fn is_solid_bar_run(
    luma: &[u8; SRC_W * SRC_H],
    start: usize,
    len: usize,
    y0: usize,
    y1: usize,
) -> bool {
    let band_h = y1 - y0;
    if band_h < 4 || len < 6 {
        return false;
    }
    let pad = if band_h <= 6 { 1 } else { 2 };
    (y0 + pad..y1 - pad).all(|y| luma[y * SRC_W + start] < 80)
}

#[derive(Copy, Clone)]
struct ColRun {
    start: usize,
    len: usize,
    has_ink: bool,
    spacer: bool,
    solid_bar: bool,
    mid_luma: u8,
}

impl ColRun {
    const fn mid(self) -> usize {
        self.start + self.len / 2
    }

    const fn is_tinted_chip_spacer(self) -> bool {
        self.spacer && self.mid_luma >= 190 && self.mid_luma <= 244
    }
}

/// Expand a horizontal band `[y0..y1)` of `luma` (`SRC_W` cols) into `out_rows` (`320` cols)
/// by adding `+64` columns strictly inside column-identical spacer/bar runs (`col[x] == col[x+1]`),
/// preserving 100% `1:1` bitmap glyphs, `45°` corners, vertical borders, chip alignment, and sliders.
fn reflow_band_horizontal(
    luma: &[u8; SRC_W * SRC_H],
    y0: usize,
    y1: usize,
    out_rows: &mut [[Gray8; crate::PANEL_W as usize]],
    pal: &Palette,
) {
    const EXTRA: usize = 64;
    let band_h = y1 - y0;

    let mut runs: Vec<ColRun> = Vec::new();
    let mut x = 0usize;
    while x < SRC_W {
        let start = x;
        while x + 1 < SRC_W && (y0..y1).all(|y| luma[y * SRC_W + x] == luma[y * SRC_W + x + 1]) {
            x += 1;
        }
        let len = x - start + 1;
        if len >= 2 {
            let has_ink = (y0..y1).any(|y| luma[y * SRC_W + start] < 180);
            let spacer = is_stretchable_spacer_run(luma, start, len, y0, y1);
            let solid_bar = is_solid_bar_run(luma, start, len, y0, y1);
            let (_, _, mid_luma) = col_stats(luma, start, y0, y1);
            runs.push(ColRun { start, len, has_ink, spacer, solid_bar, mid_luma });
        }
        x += 1;
    }

    let mut col_repeats = [1usize; SRC_W];
    let mut applied = false;

    // Case 1a: Unlabelled framed progress gauge (`DetailBody` `[████░░░░]` — compact band
    // `<= 16px` tall with two adjacent ink-bearing runs `>= 6px` separated by `<= 2px`).
    if (3..=16).contains(&band_h) {
        for w in runs.windows(2) {
            let (r0, r1) = (w[0], w[1]);
            if r0.has_ink
                && r1.has_ink
                && (!r0.spacer || !r1.spacer)
                && r0.len >= 6
                && r1.len >= 6
                && r0.len + r1.len >= 48
                && r1.start <= r0.start + r0.len + 2
            {
                let total = r0.len + r1.len;
                let add0 = (EXTRA * r0.len + total / 2) / total;
                col_repeats[r0.mid()] += add0;
                col_repeats[r1.mid()] += EXTRA - add0;
                applied = true;
                break;
            }
        }
    }

    // Case 1b: Labelled or unlabelled slider chip (`DropLine` / `MenuLine` level bar such as
    // `Volume [████ 60% ░░░░]`): solid dark bar run(s) + tinted chip spacer run(s) (`190..=244`).
    // Scales dark fill proportionally AND splits `+32 / +32` around any centred `SplitText` label!
    if !applied && (7..=22).contains(&band_h) {
        let chip_runs: Vec<ColRun> = runs
            .iter()
            .copied()
            .filter(|r| r.start >= 36 && (r.solid_bar || (r.is_tinted_chip_spacer() && r.len >= 6)))
            .collect();
        let has_dark = chip_runs.iter().any(|r| r.solid_bar);
        let has_light = chip_runs.iter().any(|r| r.is_tinted_chip_spacer());
        if has_dark && has_light {
            let c_x0 = chip_runs[0].start;
            let last = chip_runs[chip_runs.len() - 1];
            let c_x1 = last.start + last.len;
            let c_w = c_x1 - c_x0;
            if c_w >= 56 {
                let last_dark = chip_runs.iter().copied().rfind(|r| r.solid_bar).unwrap();
                let fill_w = (last_dark.start + last_dark.len) - c_x0;
                let want_dark = (EXTRA * fill_w + c_w / 2) / c_w;
                let want_light = EXTRA - want_dark;
                let mid_x = (c_x0 + c_x1) / 2;
                let left_r: Vec<ColRun> =
                    chip_runs.iter().copied().filter(|r| r.start + r.len <= mid_x + 4).collect();
                let right_r: Vec<ColRun> = chip_runs
                    .iter()
                    .copied()
                    .filter(|r| r.start >= mid_x.saturating_sub(4) && r.start + r.len > mid_x + 4)
                    .collect();

                if !left_r.is_empty() && !right_r.is_empty() {
                    let left_dark =
                        left_r.iter().copied().filter(|r| r.solid_bar).max_by_key(|r| r.len);
                    let right_dark =
                        right_r.iter().copied().filter(|r| r.solid_bar).max_by_key(|r| r.len);
                    let left_light =
                        left_r.iter().copied().filter(|r| !r.solid_bar).max_by_key(|r| r.len);
                    let right_light =
                        right_r.iter().copied().filter(|r| !r.solid_bar).max_by_key(|r| r.len);

                    let d_left =
                        if right_dark.is_some() { want_dark.min(EXTRA / 2) } else { want_dark };
                    let d_right = want_dark - d_left;
                    let l_left = if left_light.is_some() {
                        (EXTRA / 2).saturating_sub(d_left).min(want_light)
                    } else {
                        0
                    };
                    let l_right = want_light - l_left;

                    if let Some(r) = left_dark {
                        col_repeats[r.mid()] += d_left;
                    }
                    if d_right > 0 {
                        if let Some(r) = right_dark.or(left_dark) {
                            col_repeats[r.mid()] += d_right;
                        }
                    }
                    if let Some(r) = left_light {
                        col_repeats[r.mid()] += l_left;
                    }
                    if l_right > 0 {
                        if let Some(r) = right_light.or(left_light) {
                            col_repeats[r.mid()] += l_right;
                        }
                    }
                } else {
                    let rd = chip_runs
                        .iter()
                        .copied()
                        .filter(|r| r.solid_bar)
                        .max_by_key(|r| r.len)
                        .unwrap();
                    let rl = chip_runs
                        .iter()
                        .copied()
                        .filter(|r| !r.solid_bar)
                        .max_by_key(|r| r.len)
                        .unwrap();
                    col_repeats[rd.mid()] += want_dark;
                    col_repeats[rl.mid()] += want_light;
                }
                applied = true;
            }
        }
    }

    // Case 1c: Symmetric tinted chip (`City [ London ]`, `Station [ Capital London ]`,
    // `Audio device < Speaker >`, `DropPicker`, `PageHeader` centred status, or 100%-filled dark chip).
    if !applied {
        let tinted: Vec<ColRun> = runs
            .iter()
            .copied()
            .filter(|r| r.start >= 36 && r.is_tinted_chip_spacer() && r.len >= 14)
            .collect();
        if tinted.len() >= 2 {
            let (r0, r1) = (tinted[0], tinted[tinted.len() - 1]);
            if r1.start > r0.start + r0.len {
                col_repeats[r0.mid()] += EXTRA / 2;
                col_repeats[r1.mid()] += EXTRA - EXTRA / 2;
                applied = true;
            }
        }
        if !applied && (7..=22).contains(&band_h) {
            let dark_flank: Vec<ColRun> = runs
                .iter()
                .copied()
                .filter(|r| r.start >= 36 && r.solid_bar && r.len >= 14)
                .collect();
            if dark_flank.len() >= 2 {
                let (r0, r1) = (dark_flank[0], dark_flank[dark_flank.len() - 1]);
                if r1.start > r0.start + r0.len {
                    col_repeats[r0.mid()] += EXTRA / 2;
                    col_repeats[r1.mid()] += EXTRA - EXTRA / 2;
                    applied = true;
                }
            }
        }
    }

    // Case 2: Symmetric outer margins (`Modal`, `TextInputBody`, or centred `CanvasBody` / status text).
    if !applied {
        let left_margin = runs.iter().copied().find(|r| r.spacer && r.start <= 8 && r.len >= 8);
        let right_margin = runs
            .iter()
            .copied()
            .rev()
            .find(|r| r.spacer && r.start + r.len >= SRC_W - 8 && r.len >= 8);
        let max_interior = runs
            .iter()
            .filter(|r| r.spacer && r.start > 8 && r.start < SRC_W - 20)
            .map(|r| r.len)
            .max()
            .unwrap_or(0);

        if let (Some(lm), Some(rm)) = (left_margin, right_margin) {
            if lm.start < rm.start
                && (max_interior < 24
                    || (lm.len >= 16 && rm.len >= 16 && lm.len.abs_diff(rm.len) <= 28))
            {
                col_repeats[lm.mid()] += EXTRA / 2;
                col_repeats[rm.mid()] += EXTRA - EXTRA / 2;
                applied = true;
            }
        }
    }

    // Case 3: Standard UI row (`MenuLine`, `SelectorFrame`, `DetailRow`, `rule()` divider,
    // left-aligned `PageHeader`, or momentarily-pressed inverted `MenuLine`).
    if !applied {
        if let Some(best) = runs
            .iter()
            .copied()
            .filter(|r| {
                r.spacer
                    && r.start + r.len > 6
                    && r.start < SRC_W - 2
                    && (r.len >= 24 || (r.start + r.len >= SRC_W - 12 && r.len >= 12))
            })
            .max_by_key(|r| r.len)
        {
            let anchor = best.mid().clamp(2, SRC_W - 3);
            col_repeats[anchor] += EXTRA;
            applied = true;
        } else if let Some(best) =
            runs.iter().copied().filter(|r| r.solid_bar && r.len >= 64).max_by_key(|r| r.len)
        {
            col_repeats[best.mid()] += EXTRA;
            applied = true;
        }
    }

    // Case 4: Fallback — centre `SRC_W` at `1:1` with `+32px` margins on each side.
    if !applied {
        col_repeats[0] += EXTRA / 2;
        col_repeats[SRC_W - 1] += EXTRA - EXTRA / 2;
    }

    for (ry, sy) in (y0..y1).enumerate() {
        let srow = sy * SRC_W;
        let out = &mut out_rows[ry];
        let mut dx = 0usize;
        for sx in 0..SRC_W {
            let px = blend_rgb(pal.black, pal.white, luma[srow + sx]);
            for _ in 0..col_repeats[sx] {
                if dx < crate::PANEL_W as usize {
                    out[dx] = px;
                    dx += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fit, scale_from_xrgb, scale_gray8, AppScaleMode};
    use crate::pixel::Gray8;

    #[test]
    fn a_frame_of_one_value_keeps_it() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let col = Gray8::from_rgb(44, 132, 245);
        let src = vec![col; 320 * 200]; // not-a-panel-dimension
        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        fit(&src, 320, 200, &mut dst, pw, ph); // not-a-panel-dimension
        let middle = (ph / 2 * pw + pw / 2) as usize;
        assert_eq!(dst[middle], col, "the middle is the image");
        assert_eq!(dst[(ph / 2 * pw) as usize].0, 0, "the left margin is untouched");
    }

    #[test]
    fn reflow_repositions_soft_buttons_over_cardputer_keys_4_to_8() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let (uw, uh) = (256usize, 144usize); // not-a-panel-dimension
        let white = Gray8::from_rgb(255, 255, 255);
        let black = Gray8::from_rgb(0, 0, 0);
        let mut src = vec![white; uw * uh];

        // Top 13px inverted status bar.
        for y in 0..13 {
            for x in 0..uw {
                src[y * uw + x] = black;
            }
        }
        // Slot 0 (`0..48`) and Slot 4 (`208..256`) unpressed soft buttons at `y = 130..144`.
        for sx0 in [0usize, 208] {
            for x in sx0 + 3..sx0 + 45 {
                src[130 * uw + x] = black;
            }
        }

        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        scale_gray8(&src, uw as u32, uh as u32, &mut dst, pw, ph, AppScaleMode::Reflow);

        let pal = crate::theme_choice::current().palette();
        let want_edge = Gray8::from_rgb(pal.soft_edge.0, pal.soft_edge.1, pal.soft_edge.2);
        let want_canvas = Gray8::from_rgb(pal.white.0, pal.white.1, pal.white.2);

        // Slot 0 now sits centred at X = 48 (`dx = 22..74`), Slot 4 at X = 272 (`dx = 246..298`),
        // while Slot 2 (`X = 160`) stays empty canvas!
        assert_eq!(dst[(156 * pw + 48) as usize], want_edge, "Slot 0 top edge over Key 4");
        assert_eq!(dst[(156 * pw + 160) as usize], want_canvas, "Empty Slot 2 stays clear");
        assert_eq!(dst[(156 * pw + 272) as usize], want_edge, "Slot 4 top edge over Key 8");
    }

    #[test]
    fn fill_mode_expands_upstream_bundle_across_entire_320x170_panel() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let col = Gray8::from_rgb(255, 255, 255);
        let (uw, uh) = (256u32, 144u32); // not-a-panel-dimension
        let src = vec![col; (uw * uh) as usize];
        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        scale_gray8(&src, uw, uh, &mut dst, pw, ph, AppScaleMode::Fill);
        assert_eq!(dst[0], col, "top-left corner filled");
        assert_eq!(dst[(pw * ph - 1) as usize], col, "bottom-right corner filled");
    }

    #[test]
    fn pixel_1x_mode_centres_upstream_bundle_inside_320x170() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let col = Gray8::from_rgb(255, 255, 255);
        let (uw, uh) = (256u32, 144u32); // not-a-panel-dimension
        let src = vec![col; (uw * uh) as usize];
        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        scale_gray8(&src, uw, uh, &mut dst, pw, ph, AppScaleMode::Pixel1x);
        assert_eq!(dst[0], Gray8(0), "top-left margin stays clear");
        assert_eq!(dst[(13 * pw + 32) as usize], col, "centred image starts at (32, 13)");
        assert_eq!(dst[(156 * pw + 287) as usize], col, "centred image ends at (287, 156)");
        assert_eq!(dst[(157 * pw + 288) as usize], Gray8(0), "bottom-right margin stays clear");
    }

    #[test]
    fn averaging_halves_a_checkerboard() {
        let a = Gray8(0);
        let b = Gray8::from_rgb(255, 255, 255);
        let src = vec![a, b, a, b, b, a, b, a, a, b, a, b, b, a, b, a];
        let mut dst = vec![Gray8(9); 4];
        fit(&src, 4, 4, &mut dst, 2, 2);
        let want = Gray8::from_rgb(127, 127, 127);
        assert!(dst.iter().all(|p| *p == want));
    }

    #[test]
    fn reflow_never_stretches_ink_blocks_or_softbarless_monochrome_text() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let (uw, uh) = (256usize, 144usize); // not-a-panel-dimension
        let white = Gray8::from_rgb(255, 255, 255);
        let black = Gray8::from_rgb(0, 0, 0);
        let pal = crate::theme_choice::current().palette();
        let want_ink = Gray8::from_rgb(pal.black.0, pal.black.1, pal.black.2);

        // 1. Monochrome screen WITHOUT standard 5-slot softkey gaps (e.g. full-screen browser
        //    or custom virtual keyboard): a 1px vertical stem at `x = 11` must stay 1px wide!
        let mut src = vec![white; uw * uh];
        for x in 0..uw {
            src[135 * uw + x] = black; // continuous bottom bar (no 4px softkey gaps)
        }
        for y in 30..40 {
            src[y * uw + 11] = black; // 1px character stem
        }
        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        scale_gray8(&src, uw as u32, uh as u32, &mut dst, pw, ph, AppScaleMode::Reflow);
        let stem_px = (0..pw as usize).filter(|&x| dst[48 * pw as usize + x] == want_ink).count();
        assert_eq!(stem_px, 1, "1px glyph stem must remain 1px wide without Fill stretch");

        // 2. Standard Flipper SoftBar screen with a dense row containing a 20px solid ink block
        //    and alternating glyphs across the rest of the row: the 20px block must stay 20px!
        let mut src2 = vec![white; uw * uh];
        for x in 10..30 {
            for y in 20..28 {
                src2[y * uw + x] = black; // 20px wide filled block
            }
        }
        for x in (32..250).step_by(2) {
            src2[22 * uw + x] = black; // dense text columns across rest of line
        }
        scale_gray8(&src2, uw as u32, uh as u32, &mut dst, pw, ph, AppScaleMode::Reflow);
        // Row `sy = 24` (shifted `+3px` to `dy = 27`) contains ONLY the 20px block — must stay 20px!
        let block_w = (0..pw as usize).filter(|&x| dst[27 * pw as usize + x] == want_ink).count();
        assert_eq!(block_w, 20, "ink block must stay 20px and never absorb +64 column repeats");
    }

    #[test]
    fn a_capture_packs_rgb565() {
        let (r, g, b) = (200u8, 100u8, 50u8);
        let src: Vec<u8> = std::iter::repeat_n([b, g, r, 0], 4).flatten().collect();
        let mut dst = vec![Gray8(0); 4];
        scale_from_xrgb(&src, 8, true, 2, 2, &mut dst, 2, 2, AppScaleMode::Fill);
        let want = Gray8::from_rgb(r, g, b);
        assert!(dst.iter().all(|p| *p == want));
        let mut fit_dst = vec![Gray8(0); 4];
        super::fit_from_xrgb(&src, 8, true, 2, 2, &mut fit_dst, 2, 2, None);
        assert!(fit_dst.iter().all(|p| *p == want));
    }

    #[test]
    fn reflow_never_stretches_vertical_glyph_stems_or_misaligns_selector_chips() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let (uw, uh) = (256usize, 144usize); // not-a-panel-dimension
        let white = Gray8::from_rgb(255, 255, 255);
        let chip = Gray8::from_rgb(229, 229, 229);
        let black = Gray8::from_rgb(0, 0, 0);
        let pal = crate::theme_choice::current().palette();
        let want_ink = Gray8::from_rgb(pal.black.0, pal.black.1, pal.black.2);

        let mut src = vec![white; uw * uh];
        for y in 0..13 {
            for x in 0..uw {
                src[y * uw + x] = black;
            }
        }
        // Row 1 (`y = 31..42`): "City" vertical stem at `x = 8` (`y = 33..41`, 8px tall) +
        // tinted chip `x = 71..251` with centred stem at `x = 161` (`y = 33..41`, 8px tall).
        for y in 31..42 {
            for x in 71..251 {
                src[y * uw + x] = chip;
            }
        }
        for y in 33..41 {
            src[y * uw + 8] = black;
            src[y * uw + 161] = black;
        }

        // Row 2 (`y = 61..72`): "Volume" 60% slider (`x = 71..179` black, `x = 179..251` chip,
        // centred white glyph stem at `x = 161`).
        for y in 61..72 {
            for x in 71..179 {
                src[y * uw + x] = black;
            }
            for x in 179..251 {
                src[y * uw + x] = chip;
            }
        }
        for y in 63..70 {
            src[y * uw + 161] = white;
        }

        // Row 3 (`y = 80..96`): `SelectorFrame` with 1px top border (`y = 80`) and 2px bottom
        // drop shadow (`y = 94, 95`), plus inner chip `x = 71..251` and centred stem `x = 161`.
        for x in 4..252 {
            src[80 * uw + x] = black;
            src[94 * uw + x] = black;
            src[95 * uw + x] = black;
        }
        for y in 81..94 {
            src[y * uw + 3] = black;
            src[y * uw + 252] = black;
            for x in 71..251 {
                src[y * uw + x] = chip;
            }
        }
        for y in 84..91 {
            src[y * uw + 161] = black;
        }

        // Slot 0 softkey at `y = 130..144`.
        for x in 3..45 {
            src[130 * uw + x] = black;
        }

        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        scale_gray8(&src, uw as u32, uh as u32, &mut dst, pw, ph, AppScaleMode::Reflow);

        // 1. Vertical stem at `dx = 8` in Row 1 must stay 8px tall (never +3px stretched!).
        let stem_h = (13..60usize).filter(|&dy| dst[dy * pw as usize + 8] == want_ink).count();
        assert_eq!(stem_h, 8, "vertical glyph stems must never stretch vertically");

        // 2. Both Row 1 and Row 3 (`SelectorFrame`) must keep their centred label at `dx = 193`
        //    (`161 + 32`) and expand `SelectorFrame` full width (`dx = 3..316`).
        let row1_dy = (13..60usize).find(|&dy| dst[dy * pw as usize + 8] == want_ink).unwrap();
        assert_eq!(
            dst[row1_dy * pw as usize + 193],
            want_ink,
            "Row 1 chip label centred at dx=193"
        );

        let sel_mid_dy = (85..115usize)
            .find(|&dy| {
                dst[dy * pw as usize + 3] == want_ink && dst[dy * pw as usize + 193] == want_ink
            })
            .expect("SelectorFrame left border stay at dx=3 and inner label centred at dx=193");
        assert_eq!(
            dst[sel_mid_dy * pw as usize + 316],
            want_ink,
            "SelectorFrame right border expands to dx=316"
        );
    }

    fn grey(vals: &[u8]) -> Vec<Gray8> {
        vals.iter().map(|&g| Gray8::from_rgb(g, g, g)).collect()
    }

    #[test]
    fn reflow_keeps_virtual_keyboard_corner_tabs_and_continuous_tone_scenes_intact() {
        let (pw, ph) = (u32::from(crate::PANEL_W), u32::from(crate::PANEL_H));
        let (uw, uh) = (256usize, 144usize); // not-a-panel-dimension
        let white = Gray8::from_rgb(255, 255, 255);
        let black = Gray8::from_rgb(0, 0, 0);

        // 1. Narrow corner tab (`x = 4..34`, `y = 128..142`) like upstream Browser's `[123]` tab:
        //    must NOT be mistaken for a 48px SoftButton!
        let mut kb = vec![white; uw * uh];
        for x in 4..34 {
            kb[128 * uw + x] = black;
            kb[130 * uw + x] = black;
        }
        let mut dst = vec![Gray8(0); (pw * ph) as usize];
        scale_gray8(&kb, uw as u32, uh as u32, &mut dst, pw, ph, AppScaleMode::Reflow);
        let pal = crate::theme_choice::current().palette();
        let want_ink = Gray8::from_rgb(pal.black.0, pal.black.1, pal.black.2);
        // 1:1 centred at `(ox = 32, oy = 13)`: `sy = 128, sx = 10` lands at `(42, 141)`.
        assert_eq!(
            dst[141 * pw as usize + 42],
            want_ink,
            "virtual keyboard corner tab stays 1:1 intact"
        );

        // 2. Continuous-tone greyscale image (`Tone Lab`): dark `Fl0` stays dark, bright `Ce255` stays bright!
        let mut tone = vec![white; uw * uh];
        for y in 26..uh {
            for x in 0..uw {
                let g = (64 + ((x + y) % 110)) as u8;
                tone[y * uw + x] = Gray8::from_rgb(g, g, g);
            }
        }
        tone[30 * uw + 20] = black;
        tone[30 * uw + 21] = white;
        scale_gray8(&tone, uw as u32, uh as u32, &mut dst, pw, ph, AppScaleMode::Reflow);
        assert_eq!(
            dst[43 * pw as usize + 52],
            black,
            "continuous-tone black stays black (not inverted)"
        );
        assert_eq!(
            dst[43 * pw as usize + 53],
            white,
            "continuous-tone white stays white (not inverted)"
        );
    }

    #[test]
    fn a_capture_of_the_wrong_size_is_refused() {
        use super::fit_from_xrgb;
        let src = vec![255u8; 16];
        let mut dst = grey(&[0; 4]);
        fit_from_xrgb(&src, 8, true, 40, 40, &mut dst, 2, 2, None);
        assert!(dst.iter().all(|p| p.0 == 0), "nothing written");
    }

    #[test]
    fn a_turned_capture_is_fitted_the_way_up_it_is_read() {
        use super::fit_from_xrgb;
        let mut src: Vec<u8> = Vec::new();
        for v in [0u8, 255u8] {
            src.extend_from_slice(&[v, v, v, 0]);
        }
        let mid = Gray8::from_rgb(128, 128, 128);
        let mut straight = grey(&[128; 4]);
        fit_from_xrgb(&src, 8, true, 2, 1, &mut straight, 2, 2, None);
        let mut turned = grey(&[128; 4]);
        fit_from_xrgb(&src, 8, true, 2, 1, &mut turned, 2, 2, Some(true));

        let filled = |px: &[Gray8]| -> Vec<usize> { (0..4).filter(|i| px[*i] != mid).collect() };
        assert_eq!(filled(&straight), vec![0, 1], "unturned: one row, two wide");
        assert_eq!(filled(&turned), vec![0, 2], "turned: one column, two tall");

        assert_eq!(turned[0], Gray8::from_rgb(255, 255, 255), "top of turned column is light");
        assert_eq!(turned[2], Gray8::from_rgb(0, 0, 0), "bottom is dark");

        let mut whole = grey(&[128; 2]);
        super::turn_from_xrgb(&src, 8, true, 2, 1, &mut whole, true);
        let mut exact = grey(&[128; 2]);
        fit_from_xrgb(&src, 8, true, 2, 1, &mut exact, 1, 2, Some(true));
        assert_eq!(exact, whole, "a turned fit must land where the turned copy does");
    }

    #[test]
    fn a_portrait_capture_turns_onto_the_panel() {
        use super::turn_from_xrgb;
        let (sw, sh) = (4u32, 2u32);
        let luma = |v: u8| [v, v, v, 0];
        let px: Vec<[u8; 4]> = vec![
            luma(16),
            luma(64),
            luma(128),
            luma(192), // top row
            luma(32),
            luma(96),
            luma(160),
            luma(240), // bottom row
        ];
        let src: Vec<u8> = px.concat();
        let mut dst = grey(&[0; 8]);
        turn_from_xrgb(&src, sw * 4, true, sw, sh, &mut dst, true);
        let at = |x: usize, y: usize| dst[y * sh as usize + x];
        assert_eq!(at(0, 3), Gray8::from_rgb(16, 16, 16));
        assert_eq!(at(0, 0), Gray8::from_rgb(192, 192, 192));
        assert_eq!(at(1, 3), Gray8::from_rgb(32, 32, 32));
        assert_eq!(at(1, 0), Gray8::from_rgb(240, 240, 240));
    }

    #[test]
    fn a_right_turn_is_not_a_left_turn() {
        use super::turn_from_xrgb;
        let (sw, sh) = (4u32, 2u32);
        let mut src = vec![0u8; (sw * sh * 4) as usize];
        src[0..4].copy_from_slice(&[80, 80, 80, 0]);
        let (mut left, mut right) = (grey(&[0; 8]), grey(&[0; 8]));
        turn_from_xrgb(&src, sw * 4, true, sw, sh, &mut left, true);
        turn_from_xrgb(&src, sw * 4, true, sw, sh, &mut right, false);
        let mark = Gray8::from_rgb(80, 80, 80);
        assert_ne!(left, right);
        assert_eq!(left.iter().filter(|&&p| p == mark).count(), 1);
        assert_eq!(right.iter().filter(|&&p| p == mark).count(), 1);
    }

    #[test]
    fn a_turn_invents_no_greys() {
        use super::turn_from_xrgb;
        let (sw, sh) = (8u32, 6u32);
        let src: Vec<u8> = (0..sw * sh)
            .flat_map(|i| {
                let v = if i % 3 == 0 { 0u8 } else { 255 };
                [v, v, v, 0]
            })
            .collect();
        let mut dst = grey(&vec![0; (sw * sh) as usize]);
        turn_from_xrgb(&src, sw * 4, true, sw, sh, &mut dst, true);
        let dark = Gray8::from_rgb(0, 0, 0);
        let light = Gray8::from_rgb(255, 255, 255);
        assert!(dst.iter().all(|&p| p == dark || p == light));
    }

    #[test]
    fn detect_upstream_vkb_xrgb_matches_browser_address_bar_with_wide_pill_and_subtle_keycaps() {
        let (uw, uh) = (256usize, 144usize); // not-a-panel-dimension
        let mut xrgb = vec![255u8; uw * uh * 4];
        fn set_px(buf: &mut [u8], uw: usize, x: usize, y: usize, g: u8) {
            let p = (y * uw + x) * 4;
            buf[p] = g;
            buf[p + 1] = g;
            buf[p + 2] = g;
        }

        // 1. Top 13px dark StatusBar.
        for y in 0..13 {
            for x in 0..uw {
                set_px(&mut xrgb, uw, x, y, 0);
            }
        }
        // 2. Wide grey URL input pill (`g = 196`) across `x = 40..216, y = 33..49`.
        for y in 33..49 {
            for x in 40..216 {
                set_px(&mut xrgb, uw, x, y, 196);
            }
        }
        assert!(!super::detect_upstream_vkb_xrgb(
            &xrgb,
            (uw * 4) as u32,
            false,
            uw as u32,
            uh as u32
        ));

        // 3. `kb_container` top edge at `y = 75` (`x = 6..250`) + subtle 13-key rows (`g = 232` borders).
        for x in 6..250 {
            set_px(&mut xrgb, uw, x, 75, 0);
        }
        for row_y in [78usize, 94, 110] {
            for y in row_y..row_y + 13 {
                for c in 0..13usize {
                    let x0 = 10 + c * 18;
                    set_px(&mut xrgb, uw, x0, y, 232);
                    set_px(&mut xrgb, uw, x0 + 15, y, 232);
                }
            }
        }
        assert!(super::detect_upstream_vkb_xrgb(
            &xrgb,
            (uw * 4) as u32,
            false,
            uw as u32,
            uh as u32
        ));
    }
}
