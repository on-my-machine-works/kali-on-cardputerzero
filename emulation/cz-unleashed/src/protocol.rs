// SPDX-License-Identifier: MIT

#[derive(Clone)]
pub struct PanelState {
    pub lcd: [u8; 1024],
    pub light: u32,
    pub led: u32,
    pub frames: u32,
    pub speaker_freq_mhz: u32,
    pub speaker_duty_ppm: u32,
    pub ir_tx_seq: u32,
    pub ir_tx: String,
    pub usb_dev: String,
    pub hello: bool,
    pub halted: bool,
    pub off: bool,
    pub lit: bool,
    pub vibro: bool,
    pub guest_running: bool,
    pub usb_attached: bool,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            lcd: [0u8; 1024],
            light: 0,
            led: 0,
            frames: 0,
            speaker_freq_mhz: 0,
            speaker_duty_ppm: 0,
            ir_tx_seq: 0,
            ir_tx: String::new(),
            usb_dev: String::new(),
            hello: false,
            halted: false,
            off: false,
            lit: false,
            vibro: false,
            guest_running: false,
            usb_attached: false,
        }
    }
}

#[inline]
fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(10 + b - b'a'),
        b'A'..=b'F' => Some(10 + b - b'A'),
        _ => None,
    }
}

fn unquote_json_str(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes[0] != b'"' {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 1;
    while i < bytes.len() && bytes[i] != b'"' {
        let mut c = bytes[i];
        i += 1;
        if c == b'\\' {
            if i >= bytes.len() {
                return None;
            }
            c = bytes[i];
            i += 1;
        }
        out.push(c);
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    String::from_utf8(out).ok()
}

/// Returns `(accepted, visual_dirty)` so duplicate 128x64 LCD frames do not
/// trigger redundant 320x170 wl_shm redraws or wake Sway / flipctl-capture.
pub fn consume(p: &mut PanelState, line: &str) -> (bool, bool) {
    if line == "hello flipperemu panel 1" {
        let changed = !p.hello || !p.guest_running;
        p.hello = true;
        p.guest_running = true;
        return (true, changed);
    }
    if let Some(hex) = line.strip_prefix("lcd ") {
        if hex.len() != 2048 {
            return (false, false);
        }
        let hb = hex.as_bytes();
        let mut frame = [0u8; 1024];
        let mut ones = 0u32;
        for i in 0..1024 {
            let (Some(hi), Some(lo)) = (nibble(hb[i * 2]), nibble(hb[i * 2 + 1])) else {
                return (false, false);
            };
            let byte = (hi << 4) | lo;
            frame[i] = byte;
            ones += byte.count_ones();
        }
        let was_lit = p.lit;
        p.lit |= ones > 40 && ones < 8152;
        let pixels_changed = p.lcd != frame || p.lit != was_lit;
        p.lcd = frame;
        p.frames = p.frames.wrapping_add(1);
        return (true, pixels_changed);
    }
    if let Some(rest) = line.strip_prefix("backlight ") {
        let Ok(n) = rest.parse::<u32>() else {
            return (false, false);
        };
        if n > 255 || rest.starts_with('+') {
            return (false, false);
        }
        let changed = p.light != n;
        p.light = n;
        return (true, changed);
    }
    if let Some(rest) = line.strip_prefix("led ") {
        if rest.len() != 6 {
            return (false, false);
        }
        let mut v = 0u32;
        for &b in rest.as_bytes() {
            let Some(n) = nibble(b) else {
                return (false, false);
            };
            v = (v << 4) | (n as u32);
        }
        let changed = p.led != v;
        p.led = v;
        return (true, changed);
    }
    if let Some(rest) = line.strip_prefix("speaker ") {
        let mut freq: Option<u32> = None;
        let mut duty: Option<u32> = None;
        for part in rest.split_whitespace() {
            if let Some(fv) = part.strip_prefix("freq=") {
                let Ok(v) = fv.parse::<u32>() else {
                    return (false, false);
                };
                freq = Some(v);
            } else if let Some(dv) = part.strip_prefix("duty=") {
                let Ok(v) = dv.parse::<u32>() else {
                    return (false, false);
                };
                if v > 1_000_000 {
                    return (false, false);
                }
                duty = Some(v);
            }
        }
        let (Some(f), Some(d)) = (freq, duty) else {
            return (false, false);
        };
        let was_audible = p.speaker_duty_ppm > 0 && p.speaker_freq_mhz >= 20_000;
        p.speaker_freq_mhz = f;
        p.speaker_duty_ppm = d;
        let now_audible = p.speaker_duty_ppm > 0 && p.speaker_freq_mhz >= 20_000;
        return (true, was_audible != now_audible);
    }
    if let Some(rest) = line.strip_prefix("vibro ") {
        let nv = match rest {
            "0" => false,
            "1" => true,
            _ => return (false, false),
        };
        let changed = p.vibro != nv;
        p.vibro = nv;
        return (true, changed);
    }
    if let Some(rest) = line.strip_prefix("running ") {
        if rest == "1" {
            let changed = !p.guest_running;
            p.guest_running = true;
            return (true, changed);
        } else if rest == "0" || rest.starts_with("0 ") {
            let changed = p.guest_running;
            p.guest_running = false;
            return (true, changed);
        }
        return (false, false);
    }
    if let Some(rest) = line.strip_prefix("prop ") {
        if let Some(val) = rest.strip_prefix("/machine/ir tx ") {
            let Some(path) = unquote_json_str(val) else {
                return (false, false);
            };
            let has_path = !path.is_empty();
            p.ir_tx = path;
            if has_path {
                p.ir_tx_seq = p.ir_tx_seq.wrapping_add(1);
            }
            return (true, has_path);
        }
        if let Some(val) = rest.strip_prefix("/machine/soc/usb attached ") {
            let nv = match val {
                "true" => true,
                "false" => false,
                _ => return (false, false),
            };
            let changed = p.usb_attached != nv;
            p.usb_attached = nv;
            return (true, changed);
        }
        if let Some(val) = rest.strip_prefix("/machine/soc/usb device ") {
            let Some(dev) = unquote_json_str(val) else {
                return (false, false);
            };
            let changed = p.usb_dev != dev;
            p.usb_dev = dev;
            return (true, changed);
        }
        return (true, false);
    }
    if line.starts_with("halted ") {
        let changed = !p.halted;
        p.halted = true;
        return (true, changed);
    }
    if line == "power 0" {
        let changed = !p.off;
        p.off = true;
        return (true, changed);
    }
    (false, false)
}
