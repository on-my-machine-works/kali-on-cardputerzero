//! Kali Sway Wayland Desktop IPC, Quick Panel state, Companion HUD telemetry & VNC controls.
//!
//! Connects directly to `$XDG_RUNTIME_DIR/cz-desktop-sway.sock` (`i3-ipc` binary framing)
//! and `/proc` sysfs off the UI render thread so the 1.9" `Kali Desktop` Quick Panel,
//! `Desktop Info` screen, Idle status lines, and 9-row Live Input Companion HUD stay
//! locked at 60 fps.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

fn desktop_sock_path() -> PathBuf {
    crate::xdg::runtime_dir().join("cz-desktop-sway.sock")
}

fn vnc_mode_path() -> PathBuf {
    crate::xdg::config_dir().join("czctl/desktop_vnc_mode")
}

/// `cz-desktop-ctl` applies it when the desktop starts.
fn display_mode_path() -> PathBuf {
    crate::xdg::config_dir().join("czctl/desktop_display_mode")
}

fn audio_state_path() -> PathBuf {
    crate::xdg::runtime_dir().join("cz-desktop-audio")
}

const IPC_MAGIC: &[u8; 6] = b"i3-ipc";
const MSG_RUN_COMMAND: u32 = 0;
const MSG_GET_WORKSPACES: u32 = 1;
const MSG_GET_OUTPUTS: u32 = 3;
const MSG_GET_TREE: u32 = 4;

#[derive(Clone, Debug)]
pub struct DesktopSnap {
    pub active: bool,
    pub workspace: u8,
    /// Bitmask (`1 << (ws - 1)`) of workspaces `1..=5` currently holding windows/containers.
    pub occupied_mask: u8,
    /// Total tiled/floating application windows open across the desktop.
    pub window_count: u8,
    pub focused_title: String,
    pub output_label: String,
    pub output_mode: String,
    pub audio_hdmi: bool,
    pub vnc: &'static str,
    pub cpu_pct: i32,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
    pub ram_pct: i32,
    pub zram_used_mb: u32,
    pub zram_total_mb: u32,
    pub cpu_temp_c: Option<i32>,
    pub net_line: String,
    pub primary_ip: String,
    pub layout_idx: usize,
    pub res_idx: usize,
    pub at: Option<Instant>,
    pub inflight: bool,
}

impl PartialEq for DesktopSnap {
    fn eq(&self, other: &Self) -> bool {
        self.active == other.active
            && self.workspace == other.workspace
            && self.occupied_mask == other.occupied_mask
            && self.window_count == other.window_count
            && self.focused_title == other.focused_title
            && self.output_label == other.output_label
            && self.output_mode == other.output_mode
            && self.audio_hdmi == other.audio_hdmi
            && self.vnc == other.vnc
            && self.cpu_pct == other.cpu_pct
            && self.ram_used_mb == other.ram_used_mb
            && self.ram_total_mb == other.ram_total_mb
            && self.ram_pct == other.ram_pct
            && self.zram_used_mb == other.zram_used_mb
            && self.zram_total_mb == other.zram_total_mb
            && self.cpu_temp_c == other.cpu_temp_c
            && self.net_line == other.net_line
            && self.primary_ip == other.primary_ip
            && self.layout_idx == other.layout_idx
            && self.res_idx == other.res_idx
    }
}

impl Eq for DesktopSnap {}

impl Default for DesktopSnap {
    fn default() -> Self {
        Self {
            active: false,
            workspace: 1,
            occupied_mask: 1,
            window_count: 0,
            focused_title: String::new(),
            output_label: String::new(),
            output_mode: String::new(),
            audio_hdmi: false,
            vnc: "off",
            cpu_pct: 0,
            ram_used_mb: 0,
            ram_total_mb: 0,
            ram_pct: 0,
            zram_used_mb: 0,
            zram_total_mb: 0,
            cpu_temp_c: None,
            net_line: String::new(),
            primary_ip: String::new(),
            layout_idx: 0,
            res_idx: 0,
            at: None,
            inflight: false,
        }
    }
}

impl DesktopSnap {
    /// Visual 5-slot workspace bar, e.g. `"[1] 2• 3  4  5"`.
    pub fn workspace_strip(&self) -> String {
        format_workspace_strip(self.workspace, self.occupied_mask)
    }

    /// Compact VNC endpoint string when VNC is enabled, e.g. `"192.168.1.42:5900 (kali)"`.
    pub fn vnc_endpoint(&self) -> Option<String> {
        match self.vnc {
            "usb" => Some("10.55.0.1:5900 (kali)".into()),
            "lan" => {
                let ip = if self.primary_ip.is_empty() { "0.0.0.0" } else { &self.primary_ip };
                Some(format!("{ip}:5900 (kali)"))
            }
            _ => None,
        }
    }
}

pub const LAYOUTS: [(&str, &str); 4] = [
    ("Split H", "layout splith"),
    ("Split V", "layout splitv"),
    ("Tabbed", "layout tabbed"),
    ("Full", "fullscreen toggle"),
];

pub const RESOLUTIONS: [(&str, &str); 3] =
    [("Auto", "preferred"), ("1080p", "1920x1080"), ("720p", "1280x720")];

pub const VNC_MODES: [&str; 3] = ["off", "usb", "lan"];

fn cache() -> &'static Mutex<DesktopSnap> {
    static SNAP: OnceLock<Mutex<DesktopSnap>> = OnceLock::new();
    SNAP.get_or_init(|| {
        let saved = std::fs::read_to_string(display_mode_path()).unwrap_or_default();
        Mutex::new(DesktopSnap { res_idx: resolution_index(&saved), ..Default::default() })
    })
}

fn resolution_index(saved: &str) -> usize {
    RESOLUTIONS.iter().position(|(_, mode)| *mode == saved.trim()).unwrap_or(0)
}

pub fn socket_live() -> bool {
    desktop_sock_path().exists()
}

pub fn format_workspace_strip(active_ws: u8, occupied_mask: u8) -> String {
    let active = active_ws.clamp(1, 5);
    let mut parts = Vec::with_capacity(5);
    for ws in 1..=5u8 {
        let has_win = (occupied_mask & (1 << (ws - 1))) != 0;
        if ws == active {
            parts.push(format!("[{ws}]"));
        } else if has_win {
            parts.push(format!("{ws}*"));
        } else {
            parts.push(format!("{ws}"));
        }
    }
    parts.join(" ")
}

fn sway_ipc_on(stream: &mut UnixStream, kind: u32, payload: &str) -> Option<String> {
    let body = payload.as_bytes();
    let mut hdr = [0u8; 14];
    hdr[..6].copy_from_slice(IPC_MAGIC);
    hdr[6..10].copy_from_slice(&(body.len() as u32).to_ne_bytes());
    hdr[10..14].copy_from_slice(&kind.to_ne_bytes());
    stream.write_all(&hdr).ok()?;
    if !body.is_empty() {
        stream.write_all(body).ok()?;
    }

    let mut reply_hdr = [0u8; 14];
    stream.read_exact(&mut reply_hdr).ok()?;
    if &reply_hdr[..6] != IPC_MAGIC {
        return None;
    }
    let len = u32::from_ne_bytes([reply_hdr[6], reply_hdr[7], reply_hdr[8], reply_hdr[9]]) as usize;
    if len > 2 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Send an `i3-ipc` / `sway-ipc` request to `$XDG_RUNTIME_DIR/cz-desktop-sway.sock`.
pub fn sway_ipc(kind: u32, payload: &str) -> Option<String> {
    let mut stream = UnixStream::connect(desktop_sock_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    sway_ipc_on(&mut stream, kind, payload)
}

pub fn sway_command(cmd: &str) -> bool {
    sway_ipc(MSG_RUN_COMMAND, cmd).is_some_and(|r| !r.contains("\"success\":false"))
}

/// Extract `(focused_workspace, occupied_mask)` from `GET_WORKSPACES` JSON.
pub fn parse_workspaces(json: &str) -> (u8, u8) {
    let mut focused = 1u8;
    let mut mask = 0u8;
    for chunk in json.split('{') {
        let Some(num) = extract_json_u32(chunk, "\"num\":") else { continue };
        if (1..=5).contains(&num) {
            mask |= 1u8 << (num - 1);
            if chunk.contains("\"focused\":true") || chunk.contains("\"focused\": true") {
                focused = num as u8;
            }
        }
    }
    if mask == 0 {
        mask = 1;
    }
    (focused, mask)
}

/// Extract `(window_count, focused_title)` from `GET_TREE` JSON.
pub fn parse_tree_summary(json: &str) -> (u8, Option<String>) {
    let mut wins = 0u8;
    let mut title = None;
    for chunk in json.split('{') {
        let is_ws_or_out = chunk.contains("\"type\":\"workspace\"")
            || chunk.contains("\"type\":\"output\"")
            || chunk.contains("\"type\":\"root\"");
        if is_ws_or_out {
            continue;
        }
        let has_app = extract_json_str(chunk, "\"app_id\":").is_some_and(|s| !s.is_empty())
            || chunk.contains("\"window\":");
        let name = extract_json_str(chunk, "\"name\":");
        if has_app && name.as_deref() != Some("__i3_scratch") {
            wins = wins.saturating_add(1);
        }
        let is_focused = chunk.contains("\"focused\":true") || chunk.contains("\"focused\": true");
        if is_focused && title.is_none() {
            if let Some(n) =
                name.filter(|n| !n.is_empty() && n != "root" && !n.starts_with("HEADLESS-"))
            {
                title = Some(truncate_chars(&n, 24));
            } else if let Some(app_id) =
                extract_json_str(chunk, "\"app_id\":").filter(|a| !a.is_empty())
            {
                title = Some(truncate_chars(&app_id, 24));
            }
        }
    }
    (wins, title)
}

/// Extract `(short_output_label, mode_str)` from `GET_OUTPUTS` JSON.
pub fn parse_output_details(json: &str) -> (Option<String>, Option<String>) {
    let mut label = None;
    let mut mode = None;
    for chunk in json.split('{') {
        if label.is_none() {
            if let Some(name) = extract_json_str(chunk, "\"name\":") {
                if name.starts_with("HDMI") {
                    label = Some("HDMI".into());
                } else if name.starts_with("HEADLESS") {
                    label = Some("Virtual".into());
                }
            }
        }
        if mode.is_none() {
            if let (Some(w), Some(h)) =
                (extract_json_u32(chunk, "\"width\":"), extract_json_u32(chunk, "\"height\":"))
            {
                if w >= 400 && h >= 200 {
                    if let Some(mhz) = extract_json_u32(chunk, "\"refresh\":") {
                        let hz = (mhz + 500) / 1000;
                        mode = Some(format!("{w}x{h}@{hz}Hz"));
                    } else {
                        mode = Some(format!("{w}x{h}"));
                    }
                }
            }
        }
    }
    (label, mode)
}

fn extract_json_u32(hay: &str, key: &str) -> Option<u32> {
    let pos = hay.find(key)?;
    let after = hay[pos + key.len()..].trim_start();
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

fn extract_json_str(hay: &str, key: &str) -> Option<String> {
    let pos = hay.find(key)?;
    let rest = hay[pos + key.len()..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            _ => out.push(c),
        }
    }
    None
}

fn truncate_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(2)).collect();
        t.push_str("..");
        t
    }
}

fn read_mem_and_zram() -> (u32, u32, i32, u32, u32) {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;
    if let Ok(txt) = std::fs::read_to_string("/proc/meminfo") {
        for line in txt.lines() {
            let mut it = line.split_whitespace();
            let Some(k) = it.next() else { continue };
            let Some(v) = it.next().and_then(|n| n.parse::<u64>().ok()) else { continue };
            match k {
                "MemTotal:" => total_kb = v,
                "MemAvailable:" => avail_kb = v,
                "SwapTotal:" => swap_total_kb = v,
                "SwapFree:" => swap_free_kb = v,
                _ => {}
            }
        }
    }
    let total_mb = (total_kb / 1024) as u32;
    let used_mb = (total_kb.saturating_sub(avail_kb) / 1024) as u32;
    let pct = if total_mb > 0 {
        ((used_mb as i64 * 100) / total_mb as i64).clamp(0, 100) as i32
    } else {
        0
    };
    let zram_mb = (swap_total_kb.saturating_sub(swap_free_kb) / 1024) as u32;
    (used_mb, total_mb, pct, zram_mb, (swap_total_kb / 1024) as u32)
}

fn read_cpu_pct() -> i32 {
    static PREV: OnceLock<Mutex<(u64, u64, i32, Instant)>> = OnceLock::new();
    let Ok(txt) = std::fs::read_to_string("/proc/stat") else { return 0 };
    let Some(first) = txt.lines().next() else { return 0 };
    let vals: Vec<u64> =
        first.split_whitespace().skip(1).filter_map(|t| t.parse::<u64>().ok()).collect();
    if vals.len() < 4 {
        return 0;
    }
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    let total: u64 = vals.iter().sum();

    let mut guard = PREV
        .get_or_init(|| Mutex::new((total, idle, 0, Instant::now() - Duration::from_secs(2))))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (prev_total, prev_idle, prev_pct, prev_at) = *guard;
    if prev_at.elapsed() < Duration::from_millis(400) {
        return prev_pct;
    }

    let dt = total.saturating_sub(prev_total);
    let di = idle.saturating_sub(prev_idle);
    let pct =
        (dt.saturating_sub(di) * 100).checked_div(dt).map_or(prev_pct, |v| v.clamp(0, 100) as i32);
    *guard = (total, idle, pct, Instant::now());
    pct
}

fn read_cpu_temp_c() -> Option<i32> {
    let raw = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp").ok()?;
    let mc: i32 = raw.trim().parse().ok()?;
    Some(mc / 1000)
}

fn read_net_line() -> (String, String) {
    use crate::leds::cz::Posture;
    let posture = crate::leds::cz::posture();
    if posture != Posture::Off {
        return (posture.label().to_uppercase(), String::new());
    }
    let map = crate::status::ipv4_by_interface();
    let mut entries: Vec<(u8, String, String)> = Vec::new();
    for (iface, addrs) in map {
        if iface == "lo" {
            continue;
        }
        let Some(ip) = addrs.into_iter().find(|a| !a.is_empty() && !a.starts_with("127.")) else {
            continue;
        };
        let prio = if ["wl", "lan", "en", "eth"].iter().any(|p| iface.starts_with(p)) {
            0
        } else if iface.starts_with("usb") {
            2
        } else {
            1
        };
        entries.push((prio, iface, ip));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    if let Some((_, iface, ip)) = entries.into_iter().next() {
        return (format!("{iface} {ip}"), ip);
    }
    ("offline".into(), String::new())
}

fn read_audio_hdmi() -> bool {
    if let Ok(raw) = std::fs::read_to_string(audio_state_path()) {
        return raw.trim() == "hdmi";
    }
    static LAST_SEED: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    let should_seed = {
        let mut g =
            LAST_SEED.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
            *g = Some(Instant::now());
            true
        } else {
            false
        }
    };
    if should_seed {
        if let Some(ctl) = crate::xdg::cz_bin("cz-desktop-ctl") {
            if let Ok(out) = Command::new(ctl).arg("audio-status").output() {
                return String::from_utf8_lossy(&out.stdout).trim() == "hdmi";
            }
        }
    }
    false
}

pub fn probe_live() -> DesktopSnap {
    static OUT_CACHE: OnceLock<Mutex<(String, String, Option<Instant>)>> = OnceLock::new();

    let active = socket_live();
    let vnc = vnc_mode();
    let cpu_pct = read_cpu_pct();
    let (ram_used_mb, ram_total_mb, ram_pct, zram_used_mb, zram_total_mb) = read_mem_and_zram();
    let cpu_temp_c = read_cpu_temp_c();
    let (net_line, primary_ip) = read_net_line();
    let audio_hdmi = read_audio_hdmi();

    let mut snap = DesktopSnap {
        active,
        workspace: 1,
        occupied_mask: 1,
        window_count: 0,
        focused_title: String::new(),
        output_label: String::new(),
        output_mode: String::new(),
        audio_hdmi,
        vnc,
        cpu_pct,
        ram_used_mb,
        ram_total_mb,
        ram_pct,
        zram_used_mb,
        zram_total_mb,
        cpu_temp_c,
        net_line,
        primary_ip,
        layout_idx: 0,
        res_idx: 0,
        at: Some(Instant::now()),
        inflight: false,
    };
    if active {
        if let Ok(mut stream) = UnixStream::connect(desktop_sock_path()) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

            if let Some(ws_json) = sway_ipc_on(&mut stream, MSG_GET_WORKSPACES, "") {
                let (ws, mask) = parse_workspaces(&ws_json);
                snap.workspace = ws;
                snap.occupied_mask = mask;
            }

            let need_out = {
                let g = OUT_CACHE
                    .get_or_init(|| Mutex::new((String::new(), String::new(), None)))
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if g.0.is_empty() || g.2.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
                    true
                } else {
                    snap.output_label = g.0.clone();
                    snap.output_mode = g.1.clone();
                    false
                }
            };
            if need_out {
                if let Some(out_json) = sway_ipc_on(&mut stream, MSG_GET_OUTPUTS, "") {
                    let (lbl, mode) = parse_output_details(&out_json);
                    snap.output_label = lbl.unwrap_or_else(|| "Sway".into());
                    snap.output_mode = mode.unwrap_or_default();
                    let mut g = OUT_CACHE
                        .get_or_init(|| Mutex::new((String::new(), String::new(), None)))
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    *g =
                        (snap.output_label.clone(), snap.output_mode.clone(), Some(Instant::now()));
                }
            }

            if let Some(tree_json) = sway_ipc_on(&mut stream, MSG_GET_TREE, "") {
                let (wins, title) = parse_tree_summary(&tree_json);
                snap.window_count = wins;
                snap.focused_title = title.unwrap_or_default();
            }
        }
    } else if let Some(m) = OUT_CACHE.get() {
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        g.2 = None;
    }
    snap
}

pub fn snapshot() -> DesktopSnap {
    let mut spawn_probe = false;
    let cur = {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        let stale = g.at.is_none_or(|t| t.elapsed() >= Duration::from_millis(1500));
        if stale && !g.inflight {
            g.inflight = true;
            spawn_probe = true;
        }
        g.clone()
    };
    if spawn_probe {
        thread::spawn(|| {
            let fresh = probe_live();
            let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
            let keep_layout = g.layout_idx;
            let keep_res = g.res_idx;
            *g = fresh;
            g.layout_idx = keep_layout;
            g.res_idx = keep_res;
        });
    }
    cur
}

/// Extra Idle home-screen cards showing live VNC endpoint (`<ip>:5900 (kali)`)
/// and/or active HDMI Sway Desktop status at a glance.
pub fn idle_extra_links(primary_v4: Option<&str>) -> Vec<crate::status::Link> {
    let mut extras = Vec::new();
    let vnc = vnc_mode();
    let live = socket_live();
    if vnc != "off" {
        let addr = match vnc {
            "usb" => "10.55.0.1".to_string(),
            _ => primary_v4.filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| {
                let ip = snapshot().primary_ip;
                if ip.is_empty() {
                    "0.0.0.0".into()
                } else {
                    ip
                }
            }),
        };
        extras.push(crate::status::Link {
            name: "VNC".into(),
            v4: vec![format!("{addr}:5900 (kali)")],
            v6: Vec::new(),
        });
    }
    if live {
        let snap = snapshot();
        if snap.output_label == "HDMI" || vnc == "off" {
            let out_txt = if !snap.output_mode.is_empty() {
                format!("{} {} (WS {})", snap.output_label, snap.output_mode, snap.workspace)
            } else if !snap.output_label.is_empty() {
                format!("{} (WS {})", snap.output_label, snap.workspace)
            } else {
                format!("Sway (WS {})", snap.workspace)
            };
            extras.push(crate::status::Link {
                name: "DESKTOP".into(),
                v4: vec![out_txt],
                v6: Vec::new(),
            });
        }
    }
    extras
}

pub fn main_menu_status() -> String {
    let vnc = vnc_mode();
    if Path::new("/run/cz-desktop-deps.status").exists() && !socket_live() {
        return "SETUP".into();
    }
    if socket_live() {
        let snap = snapshot();
        if vnc != "off" && snap.output_label != "HDMI" {
            "VNC".into()
        } else if !snap.output_label.is_empty() {
            snap.output_label
        } else {
            "ON".into()
        }
    } else {
        "OFF".into()
    }
}

pub fn workspace_status() -> String {
    let ws = snapshot().workspace.clamp(1, 5);
    format!("< WS {ws} >")
}

pub fn step_workspace(forward: bool) -> bool {
    let cur = {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        let next = if forward {
            if g.workspace >= 5 {
                1
            } else {
                g.workspace + 1
            }
        } else if g.workspace <= 1 {
            5
        } else {
            g.workspace - 1
        };
        g.workspace = next;
        g.at = Some(Instant::now());
        next
    };
    thread::spawn(move || {
        let _ = sway_command(&format!("workspace number {cur}"));
    });
    true
}

pub fn layout_status() -> String {
    let idx = snapshot().layout_idx % LAYOUTS.len();
    format!("< {} >", LAYOUTS[idx].0)
}

pub fn step_layout(forward: bool) -> bool {
    let idx = {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        let n = LAYOUTS.len();
        g.layout_idx = if forward { (g.layout_idx + 1) % n } else { (g.layout_idx + n - 1) % n };
        g.layout_idx
    };
    let cmd = LAYOUTS[idx].1;
    thread::spawn(move || {
        let _ = sway_command(cmd);
    });
    true
}

pub fn resolution_status() -> String {
    let idx = snapshot().res_idx % RESOLUTIONS.len();
    format!("< {} >", RESOLUTIONS[idx].0)
}

pub fn step_resolution(forward: bool) -> bool {
    let idx = {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        let n = RESOLUTIONS.len();
        g.res_idx = if forward { (g.res_idx + 1) % n } else { (g.res_idx + n - 1) % n };
        g.res_idx
    };
    let mode = RESOLUTIONS[idx].1;
    if let Err(e) =
        crate::xdg::atomic_write_file(&display_mode_path(), format!("{mode}\n").as_bytes(), 0o644)
    {
        eprintln!("desktop        display mode not saved: {e}");
    }
    thread::spawn(move || {
        let _ = sway_command(&format!("output HDMI-A-1 mode {mode}"));
        if mode != "preferred" {
            let _ = sway_command(&format!("output HEADLESS-1 mode {mode}@30Hz"));
        }
    });
    true
}

/// Give the headless desktop (VNC and the Web KVM Desktop tab) the size from
/// Kali Desktop -> Display Mode again, after a browser resized it to its window.
/// Auto means the size in the sway config.
pub fn reset_headless_size() -> bool {
    let mode = match RESOLUTIONS[snapshot().res_idx % RESOLUTIONS.len()].1 {
        "preferred" => "1024x600",
        mode => mode,
    };
    sway_command(&format!("output HEADLESS-1 mode {mode}@30Hz"))
}

pub fn audio_sink_status() -> String {
    if snapshot().audio_hdmi {
        "< HDMI >".into()
    } else {
        "< Speaker >".into()
    }
}

pub fn toggle_audio_sink() -> bool {
    let Some(ctl) = crate::xdg::cz_bin("cz-desktop-ctl") else {
        return false;
    };
    let next_hdmi = {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        g.audio_hdmi = !g.audio_hdmi;
        g.at = Some(Instant::now());
        g.audio_hdmi
    };
    let _ = std::fs::write(audio_state_path(), if next_hdmi { "hdmi\n" } else { "speaker\n" });
    thread::spawn(move || {
        let _ = Command::new(ctl).arg("audio-toggle").status();
    });
    true
}

pub fn vnc_mode() -> &'static str {
    if let Ok(s) = std::fs::read_to_string(vnc_mode_path()) {
        match s.trim() {
            "usb" => return "usb",
            "lan" => return "lan",
            _ => {}
        }
    }
    "off"
}

pub fn vnc_status() -> String {
    if vnc_stuck() {
        return "Reboot needed".into();
    }
    match vnc_mode() {
        "usb" => "< USB >".into(),
        "lan" => "< LAN >".into(),
        _ => "< OFF >".into(),
    }
}

pub fn next_vnc(forward: bool) -> &'static str {
    let cur = vnc_mode();
    let idx = VNC_MODES.iter().position(|&m| m == cur).unwrap_or(0);
    let n = VNC_MODES.len();
    VNC_MODES[if forward { (idx + 1) % n } else { (idx + n - 1) % n }]
}

/// Save the mode first. The receiver reports any later failure to apply it.
pub fn set_vnc(mode: &str) -> Result<mpsc::Receiver<String>, &'static str> {
    let ctl = crate::xdg::cz_bin("cz-desktop-ctl").ok_or("Desktop controls unavailable.")?;
    set_vnc_at(mode, &vnc_mode_path(), ctl)
}

fn set_vnc_at(
    mode: &str,
    path: &Path,
    ctl: PathBuf,
) -> Result<mpsc::Receiver<String>, &'static str> {
    crate::xdg::atomic_write_file(path, format!("{mode}\n").as_bytes(), 0o644)
        .map_err(|_| "Could not save VNC mode. Previous mode may still be active.")?;
    let (tx, rx) = mpsc::channel();
    // The file is written here in key order; `apply` reads it under a lock, so quick
    // presses end on the last choice even when their runs finish out of order.
    thread::spawn(move || {
        let why = match Command::new(ctl).args(["vnc", "apply"]).output() {
            Ok(out) if out.status.success() => return,
            Ok(out) => String::from_utf8_lossy(&out.stderr)
                .lines()
                .find_map(|l| l.strip_prefix("cz-desktop-ctl: ").map(str::to_string))
                .unwrap_or_else(|| "VNC did not switch.".into()),
            Err(e) => e.to_string(),
        };
        let _ = tx.send(why);
    });
    Ok(rx)
}

/// Remote VNC could not be stopped, so it may still be open in an earlier mode.
pub fn vnc_stuck() -> bool {
    std::fs::read_to_string(crate::xdg::runtime_dir().join("cz-desktop-vnc.mode"))
        .is_ok_and(|applied| applied.trim() == "stuck")
}

pub fn launch_desktop_action(subcmd: &'static str) -> bool {
    let Some(ctl) = crate::xdg::cz_bin("cz-desktop-ctl") else {
        return false;
    };
    thread::spawn(move || {
        if !socket_live() {
            if let Some(hotplug) = crate::xdg::cz_bin("cz-hdmi-hotplug") {
                let _ = Command::new("sudo").arg("-n").arg(hotplug).arg("always").status();
                for _ in 0..25 {
                    if socket_live() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(120));
                }
            }
        }
        let _ = Command::new(ctl).arg(subcmd).status();
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_vnc_write_returns_before_starting_apply() {
        let result = set_vnc_at("off", Path::new("/dev/null/desktop_vnc_mode"), "/bin/true".into());
        assert!(result.unwrap_err().contains("Could not save VNC mode"));
    }

    #[test]
    fn a_saved_display_mode_is_found_again() {
        for (i, (_, mode)) in RESOLUTIONS.iter().enumerate() {
            assert_eq!(resolution_index(&format!("{mode}\n")), i);
        }
        assert_eq!(resolution_index(""), 0);
        assert_eq!(resolution_index("640x480\n"), 0);
    }

    #[test]
    fn parses_workspaces_tree_and_outputs() {
        let ws = r#"[{"num":1,"focused":false},{"num":3,"focused":true}]"#;
        assert_eq!(parse_workspaces(ws), (3, 0b00101));
        assert_eq!(format_workspace_strip(3, 0b00101), "1* 2 [3] 4 5");

        let tree = r#"{"type":"root","nodes":[{"type":"workspace","focused":false},{"type":"con","focused":true,"name":"kali@cardputer: ~","app_id":"foot"}]}"#;
        let (wins, title) = parse_tree_summary(tree);
        assert_eq!(wins, 1);
        assert_eq!(title.as_deref(), Some("kali@cardputer: ~"));

        let outs = r#"[{"name":"HDMI-A-1","active":true,"current_mode":{"width":1920,"height":1080,"refresh":60000}}]"#;
        let (lbl, mode) = parse_output_details(outs);
        assert_eq!(lbl.as_deref(), Some("HDMI"));
        assert_eq!(mode.as_deref(), Some("1920x1080@60Hz"));
    }
}
