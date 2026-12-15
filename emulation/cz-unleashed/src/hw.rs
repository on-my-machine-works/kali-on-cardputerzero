// SPDX-License-Identifier: MIT

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub fn hmp_exec_lines(sock_path: &Path, cmds: &str) -> bool {
    let Ok(mut s) = UnixStream::connect(sock_path) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(400)));
    let deadline = Instant::now() + Duration::from_millis(450);
    let mut banner = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    let mut saw_prompt = false;
    while Instant::now() < deadline {
        if let Ok(n) = s.read(&mut chunk) {
            if n == 0 {
                return false;
            }
            banner.extend_from_slice(&chunk[..n]);
            if banner.windows(6).any(|w| w == b"(qemu)") {
                saw_prompt = true;
                break;
            }
        }
    }
    if !saw_prompt || s.write_all(cmds.as_bytes()).is_err() {
        return false;
    }
    let _ = s.set_read_timeout(Some(Duration::from_millis(20)));
    for _ in 0..6 {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostBattery {
    pub valid: bool,
    pub charging: bool,
    pub soc: u32,
    pub voltage_mv: u32,
    pub temperature_dk: u32,
    pub capacity_mah: u32,
    pub current_ma: i32,
}

fn sysfs_read_str(dir: &Path, leaf: &str) -> Option<String> {
    let raw = fs::read_to_string(dir.join(leaf)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn sysfs_read_i64(dir: &Path, leaf: &str) -> Option<i64> {
    sysfs_read_str(dir, leaf)?.parse::<i64>().ok()
}

pub fn battery_read_dir(dir: &Path) -> Option<HostBattery> {
    if sysfs_read_str(dir, "type")?.as_str() != "Battery" {
        return None;
    }
    let cap = sysfs_read_i64(dir, "capacity")?;
    let v_uv = sysfs_read_i64(dir, "voltage_now")?;
    let i_ua = sysfs_read_i64(dir, "current_now");
    let t_dc = sysfs_read_i64(dir, "temp").unwrap_or(250);
    let status = sysfs_read_str(dir, "status").unwrap_or_default();

    let soc = cap.clamp(0, 100) as u32;
    let mut mv = if v_uv > 0 { (v_uv / 1000) as u32 } else { 3850 };
    if mv < 3250 && soc > 3 {
        mv = 3450;
    }
    let charging = status == "Charging" || status == "Full";
    let current_ma = if let Some(ua) = i_ua {
        let mut ma = (ua / 1000) as i32;
        if charging && ma <= 0 {
            ma = 120;
        } else if !charging && ma > 0 {
            ma = -ma;
        } else if !charging && ma == 0 {
            ma = -45;
        }
        ma
    } else if charging {
        350
    } else {
        -65
    };

    let mut dk = 2731 + t_dc;
    if !(2331..=3631).contains(&dk) {
        dk = 2981;
    }
    let full_uah = sysfs_read_i64(dir, "charge_full")
        .or_else(|| sysfs_read_i64(dir, "charge_full_design"))
        .unwrap_or(0);
    let capacity_mah = if (500_000..=10_000_000).contains(&full_uah) {
        (full_uah / 1000) as u32
    } else {
        1750
    };

    Some(HostBattery {
        valid: true,
        charging,
        soc,
        voltage_mv: mv,
        temperature_dk: dk as u32,
        capacity_mah,
        current_ma,
    })
}

pub fn battery_read_host() -> Option<HostBattery> {
    if let Ok(ov) = env::var("CZ_UNLEASHED_POWER_SUPPLY") {
        if !ov.is_empty() {
            return battery_read_dir(Path::new(&ov));
        }
    }
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    for ent in entries.flatten() {
        if let Some(bat) = battery_read_dir(&ent.path()) {
            return Some(bat);
        }
    }
    None
}

pub fn battery_format_hmp(b: &HostBattery) -> String {
    format!(
        "qom-set /machine/charger usb {}\n\
         qom-set /machine/gauge capacity-mah {}\n\
         qom-set /machine/gauge soc {}\n\
         qom-set /machine/gauge voltage-mv {}\n\
         qom-set /machine/gauge temperature-dk {}\n\
         qom-set /machine/gauge current-ma {}\n",
        if b.charging { "true" } else { "false" },
        b.capacity_mah,
        b.soc,
        b.voltage_mv,
        b.temperature_dk,
        b.current_ma
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CzHostStatus {
    pub battery: i32,
    pub charging: bool,
    pub wifi_connected: bool,
    pub wifi_quality: i32,
    pub ethernet: i32,
    pub os_theme: usize,
}

impl Default for CzHostStatus {
    fn default() -> Self {
        Self {
            battery: -1,
            charging: false,
            wifi_connected: false,
            wifi_quality: 0,
            ethernet: 0,
            os_theme: 0,
        }
    }
}

pub fn parse_theme_slug(raw: &str) -> Option<usize> {
    let slug = raw.split_whitespace().next()?.to_ascii_lowercase();
    match slug.as_str() {
        "kali" | "kali-dark" | "kali_dark" | "dark" => Some(0),
        "og" | "og-flipper" | "og_flipper" | "orange" | "flipper-zero" => Some(1),
        "mono" | "light" | "flipper-mono" | "flipper_mono" | "paper" => Some(2),
        "catppuccin" | "catppuccin-mocha" | "catppuccin_mocha" | "mocha" => Some(3),
        _ => None,
    }
}

fn read_theme_file(path: &Path) -> Option<(usize, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let txt = fs::read_to_string(path).ok()?;
    Some((parse_theme_slug(&txt)?, mtime))
}

pub fn load_os_theme() -> usize {
    if let Ok(env_t) = env::var("FLIPCTL_THEME") {
        if let Some(t) = parse_theme_slug(&env_t) {
            return t;
        }
    }
    let cfg_base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var("HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        });

    if let Some(base) = cfg_base {
        let cz = read_theme_file(&base.join("czctl/theme"));
        let fl = read_theme_file(&base.join("flipctl/theme"));
        match (cz, fl) {
            (Some((t1, m1)), Some((t2, m2))) => return if m2 > m1 { t2 } else { t1 },
            (Some((t1, _)), None) => return t1,
            (None, Some((t2, _))) => return t2,
            (None, None) => {}
        }
    }
    let uid = unsafe { libc::getuid() };
    if let Some((t, _)) = read_theme_file(Path::new(&format!("/run/user/{uid}/czctl/theme"))) {
        return t;
    }
    0
}

use crate::assets::{
    CZ_LCD_KALI, CZ_LCD_MOCHA, CZ_LCD_MONO, CZ_LCD_ORANGE, CZ_THEME_CATPPUCCIN_MOCHA,
    CZ_THEME_FLIPPER_MONO, CZ_THEME_OG_FLIPPER,
};

pub fn os_theme_to_lcd_mode(os_theme: usize) -> usize {
    match os_theme {
        CZ_THEME_OG_FLIPPER => CZ_LCD_ORANGE,
        CZ_THEME_FLIPPER_MONO => CZ_LCD_MONO,
        CZ_THEME_CATPPUCCIN_MOCHA => CZ_LCD_MOCHA,
        _ => CZ_LCD_KALI,
    }
}

pub fn load_lcd_override() -> Option<usize> {
    match fs::read_to_string("lcd.theme").ok().as_deref().map(str::trim) {
        Some("orange") | Some("og") => Some(CZ_LCD_ORANGE),
        Some("kali") => Some(CZ_LCD_KALI),
        Some("mono") => Some(CZ_LCD_MONO),
        Some("mocha") => Some(CZ_LCD_MOCHA),
        _ => None, // Default / "auto": follow active Cyberdeck OS theme
    }
}

pub fn save_lcd_override(mode: Option<usize>) {
    let slug = match mode {
        Some(CZ_LCD_ORANGE) => "orange\n",
        Some(CZ_LCD_KALI) => "kali\n",
        Some(CZ_LCD_MONO) => "mono\n",
        Some(CZ_LCD_MOCHA) => "mocha\n",
        _ => "auto\n",
    };
    if fs::write("lcd.theme.tmp", slug).is_ok() {
        let _ = fs::rename("lcd.theme.tmp", "lcd.theme");
    }
}

fn extract_json_int(body: &str, key: &str) -> Option<i32> {
    let pat = format!("\"{key}\":");
    let rest = body.split(&pat).nth(1)?.trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '-')
        .unwrap_or(rest.len());
    rest[..end].parse::<i32>().ok()
}

fn extract_json_bool(body: &str, key: &str) -> Option<bool> {
    let pat = format!("\"{key}\":");
    let rest = body.split(&pat).nth(1)?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

pub fn parse_status_json(raw: &str, s: &mut CzHostStatus) -> bool {
    let Some(idx) = raw.find('{') else {
        return false;
    };
    let b = &raw[idx..];
    if let Some(v) = extract_json_int(b, "battery") {
        s.battery = v;
    }
    if let Some(v) = extract_json_bool(b, "charging") {
        s.charging = v;
    }
    if let Some(v) = extract_json_bool(b, "wifi_connected") {
        s.wifi_connected = v;
    }
    if let Some(v) = extract_json_int(b, "wifi_quality") {
        s.wifi_quality = v;
    }
    if let Some(rest) = b.split("\"ethernet\":\"").nth(1) {
        if rest.starts_with("usb") {
            s.ethernet = 2;
        } else if rest.starts_with("up") || rest.starts_with("real") {
            s.ethernet = 1;
        } else {
            s.ethernet = 0;
        }
    }
    true
}

pub fn poll_host_status() -> CzHostStatus {
    let mut out = CzHostStatus {
        os_theme: load_os_theme(),
        ..Default::default()
    };
    let uid = unsafe { libc::getuid() };
    let sock_path = env::var("FLIPCTL_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("/run/user/{uid}/flipctl.sock"));

    let mut got_ipc = false;
    if let Ok(mut s) = UnixStream::connect(&sock_path) {
        let _ = s.set_read_timeout(Some(Duration::from_millis(180)));
        let _ = s.set_write_timeout(Some(Duration::from_millis(180)));
        if s.write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .is_ok()
        {
            let mut resp = String::new();
            let _ = s.read_to_string(&mut resp);
            got_ipc = parse_status_json(&resp, &mut out);
        }
    }

    if !got_ipc || out.battery < 0 {
        if let Some(bat) = battery_read_host() {
            out.battery = bat.soc as i32;
            out.charging = bat.charging;
        }
    }
    out
}
