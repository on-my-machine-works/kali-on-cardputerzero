//! Inline images through the kitty graphics protocol (APC `G`). An image is RGBA
//! pixels; a placement shows all or part of one with its top-left corner on a cell
//! and moves with the text there. Nothing here draws; render.rs does.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};

/// Pixel memory for all images; past it the oldest go, unplaced ones first.
pub const MAX_TOTAL_BYTES: usize = 32 << 20;
/// One decoded image.
const MAX_IMAGE_BYTES: usize = 24 << 20;
const MAX_SIDE: u32 = 10_000;
/// Encoded data of one transmission, all chunks together.
pub const MAX_DATA: usize = 32 << 20;
const MAX_PLACEMENTS: usize = 256; // not-a-panel-dimension
/// Sixel tiles kept; past it the ones no cell shows go, then the oldest.
const TILE_CAP: usize = 16384;

/// A cell's piece of a sixel picture: `w` x `h` ARGB pixels, alpha 0 where the
/// cell shows through.
pub struct Tile {
    pub w: u16,
    pub h: u16,
    pub px: Vec<u32>,
}

pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    number: u32,
    seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub image: u32,
    pub id: u32,
    /// Row of the top-left cell. On the main screen rows are absolute (they count
    /// every row that entered the scrollback); on the alternate screen, grid rows.
    pub row: i64,
    pub col: u32,
    /// Source rectangle in the image (x, y, w, h); a 0 width or height runs to the
    /// image's edge.
    pub src: [u32; 4],
    /// Size in cells; 0 takes it from the pixels (keeping the aspect ratio when the
    /// other is set).
    pub cols: u32,
    pub rows: u32,
    /// Pixel offset inside the top-left cell.
    pub off: (u32, u32),
    pub z: i32,
}

impl Placement {
    /// The source rectangle, clipped to the image.
    pub fn src_rect(&self, img: &Image) -> (u32, u32, u32, u32) {
        let x = self.src[0].min(img.w);
        let y = self.src[1].min(img.h);
        let w = if self.src[2] == 0 { img.w - x } else { self.src[2].min(img.w - x) };
        let h = if self.src[3] == 0 { img.h - y } else { self.src[3].min(img.h - y) };
        (x, y, w, h)
    }

    /// Size on the screen in pixels, for cells of `cell` pixels.
    pub fn dest_px(&self, img: &Image, cell: (usize, usize)) -> (u32, u32) {
        let (_, _, sw, sh) = self.src_rect(img);
        let (cw, ch) = (cell.0 as u64, cell.1 as u64);
        let scale = |a: u64, num: u64, den: u64| (a * num).checked_div(den).unwrap_or(0) as u32;
        match (self.cols as u64, self.rows as u64) {
            (0, 0) => (sw, sh),
            (c, 0) => (scale(c, cw, 1), scale(c * cw, sh as u64, sw as u64)),
            (0, r) => (scale(r * ch, sw as u64, sh as u64), scale(r, ch, 1)),
            (c, r) => (scale(c, cw, 1), scale(r, ch, 1)),
        }
    }

    /// Cells covered (columns, rows), the pixel offset included; at least 1x1.
    pub fn extent(&self, img: &Image, cell: (usize, usize)) -> (usize, usize) {
        let (w, h) = self.dest_px(img, cell);
        let cols = (self.off.0 as usize + w as usize).div_ceil(cell.0.max(1));
        let rows = (self.off.1 as usize + h as usize).div_ceil(cell.1.max(1));
        (cols.max(1), rows.max(1))
    }
}

/// The terminal state a command needs: the cursor, the cell size, and the
/// placement row of grid row 0.
pub struct Ctx {
    pub cx: usize,
    pub cy: usize,
    pub cell: (usize, usize),
    pub top: i64,
    pub alt: bool,
}

#[derive(Default)]
pub struct KittyOut {
    pub reply: Vec<u8>,
    /// Cells to move the cursor by (columns, rows) after a placement.
    pub cursor: Option<(usize, usize)>,
}

/// The keys of one command. Only the ones in use are kept.
#[derive(Clone, Debug)]
struct Cmd {
    action: u8,
    format: u32,
    medium: u8,
    compression: u8,
    width: u32,
    height: u32,
    size: u32,
    offset: u32,
    id: u32,
    number: u32,
    pid: u32,
    quiet: u32,
    more: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    off_x: u32,
    off_y: u32,
    cols: u32,
    rows: u32,
    no_move: u32,
    virtual_: u32,
    z: i32,
    del: u8,
}

impl Cmd {
    fn parse(ctrl: &[u8]) -> Cmd {
        let mut c = Cmd {
            action: b't',
            format: 32,
            medium: b'd',
            compression: 0,
            width: 0,
            height: 0,
            size: 0,
            offset: 0,
            id: 0,
            number: 0,
            pid: 0,
            quiet: 0,
            more: 0,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            off_x: 0,
            off_y: 0,
            cols: 0,
            rows: 0,
            no_move: 0,
            virtual_: 0,
            z: 0,
            del: b'a',
        };
        for kv in ctrl.split(|&b| b == b',') {
            let [key, b'=', val @ ..] = kv else { continue };
            let ch = val.first().copied().unwrap_or(0);
            let num: i64 = std::str::from_utf8(val).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
            let n = num.clamp(0, u32::MAX as i64) as u32;
            match key {
                b'a' => c.action = ch,
                b't' => c.medium = ch,
                b'o' => c.compression = ch,
                b'd' => c.del = ch,
                b'f' => c.format = n,
                b's' => c.width = n,
                b'v' => c.height = n,
                b'S' => c.size = n,
                b'O' => c.offset = n,
                b'i' => c.id = n,
                b'I' => c.number = n,
                b'p' => c.pid = n,
                b'q' => c.quiet = n,
                b'm' => c.more = n,
                b'x' => c.x = n,
                b'y' => c.y = n,
                b'w' => c.w = n,
                b'h' => c.h = n,
                b'X' => c.off_x = n,
                b'Y' => c.off_y = n,
                b'c' => c.cols = n,
                b'r' => c.rows = n,
                b'C' => c.no_move = n,
                b'U' => c.virtual_ = n,
                b'z' => c.z = num.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                _ => {}
            }
        }
        c
    }

    /// `ESC _ G i=..,I=..,p=..;msg ESC \`, unless quiet says no or the command had
    /// no id to answer to.
    fn reply(&self, msg: &str, out: &mut Vec<u8>) {
        let ok = msg == "OK";
        if (self.id == 0 && self.number == 0) || self.quiet >= 2 || (ok && self.quiet == 1) {
            return;
        }
        let mut keys = Vec::new();
        if self.id != 0 {
            keys.push(format!("i={}", self.id));
        }
        if self.number != 0 {
            keys.push(format!("I={}", self.number));
        }
        if self.pid != 0 {
            keys.push(format!("p={}", self.pid));
        }
        out.extend_from_slice(format!("\x1b_G{};{msg}\x1b\\", keys.join(",")).as_bytes());
    }
}

struct Pending {
    cmd: Cmd,
    data: Vec<u8>,
    overflow: bool,
}

#[derive(Default)]
pub struct Gfx {
    pub images: HashMap<u32, Image>,
    pub main: Vec<Placement>,
    pub alt: Vec<Placement>,
    pending: Option<Pending>,
    seq: u64,
    next_id: u32,
    pub tiles: HashMap<u32, Tile>,
    next_tile: u32,
}

impl Gfx {
    pub fn placements(&self, alt: bool) -> &[Placement] {
        if alt {
            &self.alt
        } else {
            &self.main
        }
    }

    /// One APC `G` command (`body` is what follows the `G`).
    pub fn kitty(&mut self, body: &[u8], ctx: &Ctx) -> KittyOut {
        let (ctrl, payload) = match body.iter().position(|&b| b == b';') {
            Some(i) => (&body[..i], &body[i + 1..]),
            None => (body, &[][..]),
        };
        let cmd = Cmd::parse(ctrl);
        // Chunks after the first carry only `m` (and `q`); the first chunk's keys
        // apply to the whole transmission.
        if let Some(mut p) = self.pending.take() {
            if p.data.len() + payload.len() <= MAX_DATA {
                p.data.extend_from_slice(payload);
            } else {
                p.overflow = true;
            }
            if cmd.more == 1 {
                self.pending = Some(p);
                return KittyOut::default();
            }
            let mut first = p.cmd;
            first.quiet = first.quiet.max(cmd.quiet);
            if p.overflow {
                let mut out = KittyOut::default();
                first.reply("EFBIG:image data too large", &mut out.reply);
                return out;
            }
            return self.run(first, &p.data, ctx);
        }
        if cmd.more == 1 && matches!(cmd.action, b't' | b'T' | b'q') {
            let data = payload[..payload.len().min(MAX_DATA)].to_vec();
            self.pending = Some(Pending { cmd, data, overflow: payload.len() > MAX_DATA });
            return KittyOut::default();
        }
        self.run(cmd, payload, ctx)
    }

    fn run(&mut self, mut cmd: Cmd, data: &[u8], ctx: &Ctx) -> KittyOut {
        let mut out = KittyOut::default();
        match cmd.action {
            b't' | b'T' | b'q' => match load(&cmd, data) {
                Err(e) => cmd.reply(&e, &mut out.reply),
                Ok(_) if cmd.action == b'q' => cmd.reply("OK", &mut out.reply),
                Ok(img) => {
                    let id = self.store(&mut cmd, img);
                    if cmd.action == b'T' {
                        out.cursor = self.place(&cmd, id, ctx);
                    }
                    cmd.reply("OK", &mut out.reply);
                }
            },
            b'p' => match self.lookup(&mut cmd) {
                Some(id) => {
                    out.cursor = self.place(&cmd, id, ctx);
                    cmd.reply("OK", &mut out.reply);
                }
                None => cmd.reply("ENOENT:no such image", &mut out.reply),
            },
            b'd' => self.delete(&cmd, ctx),
            _ => {}
        }
        out
    }

    fn new_id(&mut self) -> u32 {
        loop {
            self.next_id = self.next_id.wrapping_sub(1);
            if self.next_id != 0 && !self.images.contains_key(&self.next_id) {
                return self.next_id;
            }
        }
    }

    /// Keeps a decoded image. A new image under an old id replaces it and its
    /// placements. With only a number (`I`), the reply names the id it got.
    fn store(&mut self, cmd: &mut Cmd, (w, h, rgba): (u32, u32, Vec<u8>)) -> u32 {
        let id = if cmd.id != 0 {
            cmd.id
        } else {
            let id = self.new_id();
            if cmd.number != 0 {
                cmd.id = id;
            }
            id
        };
        self.remove_image(id);
        self.seq += 1;
        self.images.insert(id, Image { w, h, rgba, number: cmd.number, seq: self.seq });
        self.evict(id, MAX_TOTAL_BYTES);
        id
    }

    /// The image a put command names: by id, or the newest with its number.
    fn lookup(&self, cmd: &mut Cmd) -> Option<u32> {
        if cmd.id != 0 {
            return self.images.contains_key(&cmd.id).then_some(cmd.id);
        }
        if cmd.number == 0 {
            return None;
        }
        let id = self
            .images
            .iter()
            .filter(|(_, img)| img.number == cmd.number)
            .max_by_key(|(_, img)| img.seq)
            .map(|(id, _)| *id)?;
        cmd.id = id;
        Some(id)
    }

    /// Puts the image at the cursor. A placement id replaces that placement.
    /// Returns how far the cursor moves, unless `C=1`.
    fn place(&mut self, cmd: &Cmd, image: u32, ctx: &Ctx) -> Option<(usize, usize)> {
        if cmd.virtual_ != 0 {
            // Unicode placeholder placements are not supported.
            return None;
        }
        let img = self.images.get(&image)?;
        let pl = Placement {
            image,
            id: cmd.pid,
            row: ctx.top + ctx.cy as i64,
            col: ctx.cx as u32,
            src: [cmd.x, cmd.y, cmd.w, cmd.h],
            cols: cmd.cols,
            rows: cmd.rows,
            off: (cmd.off_x.min(ctx.cell.0 as u32), cmd.off_y.min(ctx.cell.1 as u32)),
            z: cmd.z,
        };
        let extent = pl.extent(img, ctx.cell);
        let list = if ctx.alt { &mut self.alt } else { &mut self.main };
        if cmd.pid != 0 {
            list.retain(|p| !(p.image == image && p.id == cmd.pid));
        }
        list.push(pl);
        if list.len() > MAX_PLACEMENTS {
            list.remove(0);
        }
        (cmd.no_move != 1).then_some(extent)
    }

    fn delete(&mut self, cmd: &Cmd, ctx: &Ctx) {
        let what = cmd.del.to_ascii_lowercase();
        let free = cmd.del.is_ascii_uppercase();
        let Gfx { images, main, alt, .. } = self;
        let list = if ctx.alt { alt } else { main };
        let covers = |p: &Placement, col: Option<i64>, row: Option<i64>| {
            let Some(img) = images.get(&p.image) else { return false };
            let (ec, er) = p.extent(img, ctx.cell);
            let (pc, pr) = (p.col as i64, p.row - ctx.top);
            col.is_none_or(|c| c >= pc && c < pc + ec as i64)
                && row.is_none_or(|r| r >= pr && r < pr + er as i64)
        };
        let (cx, cy) = (Some(ctx.cx as i64), Some(ctx.cy as i64));
        let (x, y) = (Some(cmd.x as i64 - 1), Some(cmd.y as i64 - 1));
        let number_of = |id: u32| images.get(&id).map_or(0, |i| i.number);
        let hit = |p: &Placement| match what {
            b'a' => true,
            b'i' => p.image == cmd.id && (cmd.pid == 0 || p.id == cmd.pid),
            b'n' => number_of(p.image) == cmd.number && (cmd.pid == 0 || p.id == cmd.pid),
            b'c' => covers(p, cx, cy),
            b'p' => covers(p, x, y),
            b'q' => covers(p, x, y) && p.z == cmd.z,
            b'x' => covers(p, x, None),
            b'y' => covers(p, None, y),
            b'z' => p.z == cmd.z,
            b'r' => p.image >= cmd.x && p.image <= cmd.y,
            _ => false,
        };
        let mut gone: HashSet<u32> = HashSet::new();
        list.retain(|p| {
            let h = hit(p);
            if h {
                gone.insert(p.image);
            }
            !h
        });
        if !free {
            return;
        }
        match what {
            b'i' => {
                gone.insert(cmd.id);
            }
            b'n' => gone
                .extend(images.iter().filter(|(_, i)| i.number == cmd.number).map(|(id, _)| *id)),
            _ => {}
        }
        for id in gone {
            if !self.main.iter().chain(self.alt.iter()).any(|p| p.image == id) {
                self.images.remove(&id);
            }
        }
    }

    fn remove_image(&mut self, id: u32) {
        if self.images.remove(&id).is_some() {
            self.main.retain(|p| p.image != id);
            self.alt.retain(|p| p.image != id);
        }
    }

    pub fn bytes(&self) -> usize {
        self.images.values().map(|i| i.rgba.len()).sum()
    }

    pub fn shrink_to(&mut self, cap: usize) {
        self.evict(0, cap);
    }

    /// Keeps the pixel memory under `cap`: the oldest images go first, the ones
    /// with no placement before the rest. `keep` (the new image) stays.
    fn evict(&mut self, keep: u32, cap: usize) {
        let mut total = self.bytes();
        while total > cap {
            let used: HashSet<u32> =
                self.main.iter().chain(self.alt.iter()).map(|p| p.image).collect();
            let victim = self
                .images
                .iter()
                .filter(|(id, _)| **id != keep)
                .min_by_key(|(id, img)| (used.contains(id), img.seq))
                .map(|(id, img)| (*id, img.rgba.len()));
            let Some((id, len)) = victim else { break };
            total -= len;
            self.remove_image(id);
        }
    }

    /// The rows `top..=bot` scrolled by `delta` (up is negative). Placements that
    /// leave the region go once none of their rows is left in it.
    pub fn scroll(&mut self, alt: bool, top: i64, bot: i64, delta: i64, cell: (usize, usize)) {
        let Gfx { images, main, alt: alt_list, .. } = self;
        let list = if alt { alt_list } else { main };
        list.retain_mut(|p| {
            if p.row < top || p.row > bot {
                return true;
            }
            p.row += delta;
            let rows = images.get(&p.image).map_or(1, |i| p.extent(i, cell).1) as i64;
            p.row + rows > top && p.row <= bot
        });
    }

    /// Main-screen rows from `from` on got new absolute numbers, `by` higher.
    pub fn shift_main(&mut self, from: i64, by: i64) {
        for p in self.main.iter_mut().filter(|p| p.row >= from) {
            p.row += by;
        }
    }

    /// Drops the placements whose top-left cell is in rows `from..=to`.
    pub fn clear_rows(&mut self, alt: bool, from: i64, to: i64) {
        let list = if alt { &mut self.alt } else { &mut self.main };
        list.retain(|p| p.row < from || p.row > to);
    }

    /// Drops main-screen placements that are wholly above `oldest`, the first row
    /// still in the scrollback.
    pub fn prune(&mut self, oldest: i64, cell: (usize, usize)) {
        let Gfx { images, main, .. } = self;
        main.retain(|p| {
            let rows = images.get(&p.image).map_or(1, |i| p.extent(i, cell).1) as i64;
            p.row + rows > oldest
        });
    }

    /// Kitty state goes; sixel tiles stay, as scrollback cells may show them.
    pub fn reset(&mut self) {
        let tiles = std::mem::take(&mut self.tiles);
        *self = Gfx { next_id: self.next_id, next_tile: self.next_tile, tiles, ..Gfx::default() };
    }

    pub fn add_tile(&mut self, tile: Tile) -> u32 {
        loop {
            self.next_tile = self.next_tile.wrapping_add(1);
            if self.next_tile != 0 && !self.tiles.contains_key(&self.next_tile) {
                break;
            }
        }
        self.tiles.insert(self.next_tile, tile);
        self.next_tile
    }

    pub fn tiles_full(&self) -> bool {
        self.tiles.len() > TILE_CAP
    }

    /// Keeps the tiles in `used`; when that is still too many, the oldest go.
    pub fn keep_tiles(&mut self, used: &HashSet<u32>) {
        self.tiles.retain(|id, _| used.contains(id));
        if self.tiles.len() > TILE_CAP * 3 / 4 {
            // Ids count up from the newest backwards, wrapping past zero.
            let newest = self.next_tile;
            let mut ids: Vec<u32> = self.tiles.keys().copied().collect();
            ids.sort_by_key(|&id| std::cmp::Reverse(newest.wrapping_sub(id)));
            for id in &ids[..ids.len() - TILE_CAP * 3 / 4] {
                self.tiles.remove(id);
            }
        }
    }
}

/// Decodes the image a transmit command carries: (width, height, RGBA).
fn load(cmd: &Cmd, data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let raw = match cmd.medium {
        b'd' => b64(data),
        b'f' | b't' => {
            let path = String::from_utf8(b64(data)).map_err(|_| "EINVAL:bad file name")?;
            read_file(&path, cmd)?
        }
        b's' => read_shm(&b64(data), cmd)?,
        _ => return Err("EINVAL:unknown transmission medium".into()),
    };
    let raw = if cmd.compression == b'z' {
        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw, MAX_IMAGE_BYTES)
            .map_err(|_| "EINVAL:bad zlib data")?
    } else {
        raw
    };
    match cmd.format {
        100 => decode_png(&raw),
        24 | 32 => {
            let (w, h) = (cmd.width, cmd.height);
            let bpp = if cmd.format == 24 { 3 } else { 4 };
            check_size(w, h)?;
            let need = w as usize * h as usize * bpp;
            if raw.len() < need {
                return Err("ENODATA:not enough pixel data".into());
            }
            Ok((w, h, to_rgba(&raw[..need], bpp)))
        }
        _ => Err("EINVAL:unknown format".into()),
    }
}

fn check_size(w: u32, h: u32) -> Result<(), String> {
    if w == 0
        || h == 0
        || w > MAX_SIDE
        || h > MAX_SIDE
        || w as usize * h as usize * 4 > MAX_IMAGE_BYTES
    {
        return Err("EINVAL:bad image size".into());
    }
    Ok(())
}

/// Gray, gray+alpha, RGB or RGBA (1, 2, 3 or 4 bytes a pixel) to RGBA.
fn to_rgba(px: &[u8], bpp: usize) -> Vec<u8> {
    if bpp == 4 {
        return px.to_vec();
    }
    let mut out = Vec::with_capacity(px.len() / bpp * 4);
    for p in px.chunks_exact(bpp) {
        let rgba = match *p {
            [g] => [g, g, g, 255],
            [g, a] => [g, g, g, a],
            [r, g, b] => [r, g, b, 255],
            _ => [0, 0, 0, 0],
        };
        out.extend_from_slice(&rgba);
    }
    out
}

fn decode_png(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut dec = png::Decoder::new_with_limits(data, png::Limits { bytes: MAX_IMAGE_BYTES });
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| format!("EBADPNG:{e}"))?;
    let (w, h) = reader.info().size();
    check_size(w, h)?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("EBADPNG:{e}"))?;
    let bpp = info.color_type.samples();
    let px = &buf[..info.buffer_size()];
    if info.bit_depth != png::BitDepth::Eight || !(1..=4).contains(&bpp) {
        return Err("EBADPNG:unsupported pixel format".into());
    }
    let rows = px.chunks_exact(info.line_size).flat_map(|r| &r[..w as usize * bpp]);
    Ok((w, h, to_rgba(&rows.copied().collect::<Vec<u8>>(), bpp)))
}

/// `t=f` (a file) or `t=t` (a temporary file, removed after reading).
fn read_file(path: &str, cmd: &Cmd) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|_| "EBADF:cannot open the file")?;
    if !meta.is_file() {
        return Err("EBADF:not a regular file".into());
    }
    let mut f = std::fs::File::open(path).map_err(|_| "EBADF:cannot open the file")?;
    let data = read_part(&mut f, cmd)?;
    // The protocol only lets the terminal remove temporary files with this marker
    // in their name.
    let tmp = ["/tmp/", "/dev/shm/", "/var/tmp/"].iter().any(|d| path.starts_with(d))
        || std::env::var("TMPDIR").is_ok_and(|d| !d.is_empty() && path.starts_with(&d));
    if cmd.medium == b't' && tmp && path.contains("tty-graphics-protocol") {
        let _ = std::fs::remove_file(path);
    }
    Ok(data)
}

/// `t=s`: a POSIX shared memory object, unlinked after reading.
fn read_shm(name: &[u8], cmd: &Cmd) -> Result<Vec<u8>, String> {
    use std::os::fd::FromRawFd;
    let name = std::ffi::CString::new(name).map_err(|_| "EINVAL:bad shared memory name")?;
    // SAFETY: shm_open and shm_unlink take a NUL-terminated name; the descriptor
    // is owned by the File from here on.
    let mut f = unsafe {
        let fd = libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0);
        if fd < 0 {
            return Err("EBADF:cannot open the shared memory".into());
        }
        libc::shm_unlink(name.as_ptr());
        std::fs::File::from_raw_fd(fd)
    };
    read_part(&mut f, cmd)
}

/// `S` bytes from offset `O` (all of it when `S` is 0), at most `MAX_DATA`.
fn read_part(f: &mut std::fs::File, cmd: &Cmd) -> Result<Vec<u8>, String> {
    if cmd.offset > 0 {
        f.seek(SeekFrom::Start(cmd.offset as u64)).map_err(|_| "EBADF:cannot seek")?;
    }
    let limit = if cmd.size > 0 { (cmd.size as usize).min(MAX_DATA) } else { MAX_DATA };
    let mut data = Vec::new();
    f.take(limit as u64 + 1).read_to_end(&mut data).map_err(|_| "EBADF:cannot read")?;
    if data.len() > limit && cmd.size == 0 {
        return Err("EFBIG:file too large".into());
    }
    data.truncate(limit);
    Ok(data)
}

/// Base64, standard or URL-safe; other bytes are skipped. `=` ends a group, so
/// chunks that each carry their own padding still decode.
fn b64(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in data {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                (acc, bits) = (0, 0);
                continue;
            }
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        Ctx { cx: 0, cy: 0, cell: (6, 12), top: 0, alt: false }
    }

    fn png_of(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&vec![200; (w * h * 3) as usize]).unwrap();
        drop(wr);
        out
    }

    fn b64_enc(data: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16
                | (*c.get(1).unwrap_or(&0) as u32) << 8
                | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }

    #[test]
    fn base64_decodes_with_and_without_padding() {
        assert_eq!(b64(b"aGVsbG8="), b"hello");
        assert_eq!(b64(b"aGVsbG8"), b"hello");
        assert_eq!(b64(b"AAAAAA"), vec![0, 0, 0, 0]);
        assert_eq!(b64(b"aGk=aGk="), b"hihi");
    }

    #[test]
    fn answers_the_support_query_like_chawan_asks() {
        let mut g = Gfx::default();
        let out = g.kitty(b"i=1,s=1,v=1,a=q;AAAAAA", &ctx());
        assert_eq!(out.reply, b"\x1b_Gi=1;OK\x1b\\");
        assert!(g.images.is_empty());
        let out = g.kitty(b"i=2,s=2,v=2,a=q;AAAAAA", &ctx());
        assert!(out.reply.starts_with(b"\x1b_Gi=2;ENODATA"));
    }

    #[test]
    fn transmits_places_and_moves_a_png() {
        let mut g = Gfx::default();
        let cmd = format!(
            "C=1,s=60,v=40,x=0,y=0,X=0,Y=0,w=60,h=40,p=1,q=2,i=1,a=T,f=100,m=0;{}",
            b64_enc(&png_of(60, 40))
        );
        let out = g.kitty(cmd.as_bytes(), &Ctx { cy: 4, ..ctx() });
        assert!(out.reply.is_empty() && out.cursor.is_none());
        assert_eq!((g.images[&1].w, g.images[&1].h), (60, 40));
        assert_eq!((g.main[0].row, g.main[0].col), (4, 0));
        assert_eq!(g.main[0].extent(&g.images[&1], (6, 12)), (10, 4));
        // The same placement id moves it.
        g.kitty(b"C=1,i=1,p=1,a=p;", &Ctx { cy: 1, cx: 2, ..ctx() });
        assert_eq!(g.main.len(), 1);
        assert_eq!((g.main[0].row, g.main[0].col), (1, 2));
    }

    #[test]
    fn chunks_join_and_the_cursor_moves() {
        let mut g = Gfx::default();
        let data = b64_enc(&[255u8; 2 * 3 * 4]);
        let (a, b) = data.split_at(8);
        assert!(g
            .kitty(format!("a=T,f=32,s=2,v=3,i=7,c=3,r=2,m=1;{a}").as_bytes(), &ctx())
            .reply
            .is_empty());
        let out = g.kitty(format!("m=0;{b}").as_bytes(), &ctx());
        assert_eq!(out.reply, b"\x1b_Gi=7;OK\x1b\\");
        assert_eq!(out.cursor, Some((3, 2)));
        assert_eq!(g.main[0].dest_px(&g.images[&7], (6, 12)), (18, 24));
    }

    #[test]
    fn deletes_by_id_and_frees_with_upper_case() {
        let mut g = Gfx::default();
        let px = b64_enc(&[0u8; 4]);
        for i in 1..=3 {
            g.kitty(
                format!("a=T,s=1,v=1,i={i},q=2;{px}").as_bytes(),
                &Ctx { cx: i as usize, ..ctx() },
            );
        }
        g.kitty(b"a=d,d=i,i=1", &ctx());
        assert_eq!(g.main.len(), 2);
        assert!(g.images.contains_key(&1));
        g.kitty(b"a=d,d=I,i=2", &ctx());
        assert!(!g.images.contains_key(&2));
        g.kitty(b"a=d,d=p,x=4,y=1", &ctx());
        assert!(g.main.is_empty());
        let out = g.kitty(b"a=p,i=9", &ctx());
        assert!(out.reply.starts_with(b"\x1b_Gi=9;ENOENT"));
    }

    #[test]
    fn region_scrolls_move_placements_and_drop_the_gone() {
        let mut g = Gfx::default();
        let px = b64_enc(&[0u8; 4]);
        g.kitty(format!("a=T,s=1,v=1,i=1,q=2,C=1;{px}").as_bytes(), &Ctx { cy: 3, ..ctx() });
        g.scroll(false, 0, 10, -2, (6, 12));
        assert_eq!(g.main[0].row, 1);
        g.scroll(false, 0, 10, -2, (6, 12));
        assert!(g.main.is_empty());
    }
}
