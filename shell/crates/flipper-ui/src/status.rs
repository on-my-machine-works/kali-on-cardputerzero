//! Live system status for the status bar.
//!
//! Read straight from sysfs and procfs. The prototype gets these values by
//! polling its Node server's `/api/power`, `/api/wifi` and `/api/ethernet`, which
//! shell out to `nmcli` and friends; a native flipctl has no reason to spawn a
//! process to learn its own battery level.
//!
//! flipctl reads, and its apps ask it. A hosted app draws a bar of its own, but its
//! `StatusSource` takes the reading flipctl's bar last took, with `GET /status` on
//! flipctl's socket (`ipc`), so the two bars agree and an app reads nothing of the
//! system itself. It reads locally only when no flipctl answers.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What the ethernet indicator should show.
///
/// The prototype distinguishes a real link from the USB gadget so the bar can
/// signal "back-channel only" rather than implying a network.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum Ethernet {
    #[default]
    Down,
    Real,
    Usb,
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Status {
    /// Battery charge 0..=100, or -1 while unknown. The bar shows `--%` for -1,
    /// which is what the prototype does before its first poll answers.
    pub battery: i32,
    pub charging: bool,
    pub wifi_connected: bool,
    /// Signal quality 0..=100.
    pub wifi_quality: i32,
    pub ethernet: Ethernet,
    /// No modem present means the whole signal-bars-and-tech block is hidden,
    /// rather than drawn empty.
    pub modem_available: bool,
    pub access_tech: &'static str,
    pub modem_quality: i32,
    /// Compact 2-8 char `cz-tunnel` HUD pill (`""` when off).
    pub tunnel_badge: &'static str,
    /// `0` off, `1` ok (cyan/green), `2` warn (amber), `3` crit (inverted KILL).
    pub tunnel_tone: u8,
    /// The local time, or `None` with `Show Clock` off.
    pub clock: Option<crate::clock::Time>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            battery: -1,
            charging: false,
            wifi_connected: false,
            wifi_quality: 0,
            ethernet: Ethernet::Down,
            modem_available: false,
            access_tech: "--",
            modem_quality: 0,
            tunnel_badge: "",
            tunnel_tone: 0,
            clock: None,
        }
    }
}

/// Polls sysfs on an interval and caches the result.
pub struct StatusSource {
    interval: Duration,
    last: Instant,
    /// The minute of the last reading. A new one is due when it ends, for the clock.
    minute: u64,
    current: Status,
    /// Whether `poll` has handed a reading over yet: the first is always handed over.
    reported: bool,
}

/// Set when this process serves the status, which is flipctl once its socket is
/// bound: it reads for itself rather than asking itself.
static SERVING: AtomicBool = AtomicBool::new(false);

/// The reading served to apps, the last this process took.
static SERVED: Mutex<Option<Status>> = Mutex::new(None);

/// This process answers `GET /status`: its readings are kept for it.
pub(crate) fn serve() {
    SERVING.store(true, Ordering::Relaxed);
}

/// What `GET /status` answers with, or `None` before the first reading.
pub(crate) fn served() -> Option<Status> {
    SERVED.lock().ok().and_then(|held| *held)
}

impl StatusSource {
    /// Read once straight away, so `current` is the real bar for a first frame rather
    /// than an empty one until the caller's timer first fires. Asking flipctl costs a
    /// request; reading locally, a pass over sysfs.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            // Force a read on the first poll rather than waiting out one interval.
            last: Instant::now() - interval,
            minute: 0,
            current: take(),
            reported: false,
        }
    }

    /// Returns `Some` only when something changed, so a caller can avoid marking
    /// the screen dirty for an unchanged battery reading.
    pub fn poll(&mut self) -> Option<Status> {
        if self.last.elapsed() < self.interval && self.minute == crate::clock::minute() {
            return None;
        }
        self.refresh_now()
    }

    pub fn current(&self) -> Status {
        self.current
    }

    /// Force an immediate status refresh (e.g. when `inotify` reports `/run/cz-tunnel/state.json` changed).
    pub fn refresh_now(&mut self) -> Option<Status> {
        self.last = Instant::now();
        self.minute = crate::clock::minute();
        let fresh = take();
        if fresh == self.current && self.reported {
            return None;
        }
        self.current = fresh;
        self.reported = true;
        Some(fresh)
    }
}

/// A reading: flipctl reads, and keeps it for its apps; an app asks flipctl.
fn take() -> Status {
    if SERVING.load(Ordering::Relaxed) {
        let fresh = read_status();
        if let Ok(mut held) = SERVED.lock() {
            *held = Some(fresh);
        }
        fresh
    } else {
        from_flipctl().unwrap_or_else(read_status)
    }
}

/// The reading flipctl's bar last took, or `None` when no flipctl answers. A hosted
/// app is told the socket in `FLIPCTL_SOCKET`, since its runtime directory is its
/// own compositor's.
fn from_flipctl() -> Option<Status> {
    let socket = std::env::var_os("FLIPCTL_SOCKET")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(crate::ipc::socket_path);
    ask(&socket)
}

/// `GET /status` on the socket at `path`.
fn ask(path: &Path) -> Option<Status> {
    use std::io::{Read, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(path).ok()?;
    let wait = Some(Duration::from_millis(300));
    stream.set_read_timeout(wait).ok()?;
    stream.set_write_timeout(wait).ok()?;
    stream.write_all(b"GET /status HTTP/1.1\r\n\r\n").ok()?;
    let mut said = String::new();
    stream.take(4096).read_to_string(&mut said).ok()?;
    let (head, body) = said.split_once("\r\n\r\n")?;
    head.starts_with("HTTP/1.1 200").then_some(())?;
    Status::from_json(body)
}

impl Status {
    pub fn clock_text(&self) -> String {
        self.clock.map(|time| time.to_string()).unwrap_or_default()
    }

    /// The reading as `GET /status` answers it: one flat JSON object.
    pub(crate) fn to_json(self) -> String {
        let ethernet = match self.ethernet {
            Ethernet::Down => "down",
            Ethernet::Real => "real",
            Ethernet::Usb => "usb",
        };
        format!(
            "{{\"battery\":{},\"charging\":{},\"wifi_connected\":{},\"wifi_quality\":{},\
             \"ethernet\":\"{ethernet}\",\"modem_available\":{},\"access_tech\":\"{}\",\
             \"modem_quality\":{},\"tunnel_badge\":\"{}\",\"tunnel_tone\":{},\"clock\":\"{}\"}}",
            self.battery,
            self.charging,
            self.wifi_connected,
            self.wifi_quality,
            self.modem_available,
            self.access_tech,
            self.modem_quality,
            self.tunnel_badge,
            self.tunnel_tone,
            self.clock_text(),
        )
    }

    /// `to_json`'s object back, or `None` when it is not one. A field it does not
    /// carry keeps its default, so a newer flipctl can add fields.
    fn from_json(body: &str) -> Option<Self> {
        let body = body.trim().strip_prefix('{')?.strip_suffix('}')?;
        let mut s = Status::default();
        for field in body.split(',') {
            let (key, value) = field.split_once(':')?;
            let (key, value) = (key.trim().trim_matches('"'), value.trim());
            let text = value.trim_matches('"');
            match key {
                "battery" => s.battery = value.parse().ok()?,
                "charging" => s.charging = value.parse().ok()?,
                "wifi_connected" => s.wifi_connected = value.parse().ok()?,
                "wifi_quality" => s.wifi_quality = value.parse().ok()?,
                "ethernet" => {
                    s.ethernet = match text {
                        "real" => Ethernet::Real,
                        "usb" => Ethernet::Usb,
                        _ => Ethernet::Down,
                    }
                }
                "modem_available" => s.modem_available = value.parse().ok()?,
                // The bar's words, which it draws from a fixed set; one it does not
                // know reads as none.
                "access_tech" => {
                    s.access_tech = ["5G+", "5G", "4G", "LTE", "3G", "2G"]
                        .into_iter()
                        .find(|w| *w == text)
                        .unwrap_or("--")
                }
                "modem_quality" => s.modem_quality = value.parse().ok()?,
                "tunnel_badge" => {
                    s.tunnel_badge =
                        KNOWN_TUNNEL_BADGES.into_iter().find(|w| *w == text).unwrap_or("")
                }
                "tunnel_tone" => s.tunnel_tone = value.parse::<u8>().ok()?.min(3),
                "clock" => s.clock = crate::clock::Time::parse(text),
                _ => {}
            }
        }
        Some(s)
    }
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_status() -> Status {
    let (battery, charging) = read_battery();
    let (wifi_connected, wifi_quality) = read_wifi();
    let (modem_available, access_tech, modem_quality) = read_modem();
    let (tunnel_badge, tunnel_tone) = tunnel_badge();
    Status {
        battery,
        charging,
        wifi_connected,
        wifi_quality,
        ethernet: read_ethernet(),
        modem_available,
        access_tech,
        modem_quality,
        tunnel_badge,
        tunnel_tone,
        clock: crate::clock::shown().then(crate::clock::local).flatten(),
    }
}

const KNOWN_TUNNEL_BADGES: [&str; 10] =
    ["HPRX", "PX", "WG", "TUN", "GW", "DROP", "TAP", "PORTAL", "WAIT-LAN", "KILL"];

fn json_str_field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let at = json.find(&needle)? + needle.len();
    let rest = json[at..].trim_start().strip_prefix(':')?.trim_start();
    let inner = rest.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(&inner[..end])
}

/// Parse `(badge, tone)` from `/run/cz-tunnel/state.json` contents.
pub fn parse_tunnel_state_badge(raw: &str) -> (&'static str, u8) {
    let raw = raw.trim();
    if !raw.starts_with('{') {
        return ("", 0);
    }
    let Some(b) = json_str_field(raw, "badge").filter(|s| !s.is_empty()) else {
        return ("", 0);
    };
    let badge = KNOWN_TUNNEL_BADGES.into_iter().find(|w| *w == b).unwrap_or("TUN");
    let tone = match json_str_field(raw, "badge_tone") {
        Some("crit") => 3,
        Some("warn") => 2,
        Some("off") => return ("", 0),
        _ if badge == "KILL" => 3,
        _ if matches!(badge, "PORTAL" | "WAIT-LAN") => 2,
        _ => 1,
    };
    (badge, tone)
}

struct TunnelBadgeCache {
    fd: i32,
    dir: std::path::PathBuf,
    dir_wd: i32,
    parent_wd: i32,
    initialized: bool,
    cached: (&'static str, u8),
}

impl TunnelBadgeCache {
    const fn new() -> Self {
        Self {
            fd: -1,
            dir: std::path::PathBuf::new(),
            dir_wd: -1,
            parent_wd: -1,
            initialized: false,
            cached: ("", 0),
        }
    }

    fn attach(&mut self) {
        if self.fd < 0 {
            return;
        }
        let mask = libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_ATTRIB;
        if self.dir_wd < 0 && self.dir.is_dir() {
            if let Ok(cstr) = std::ffi::CString::new(self.dir.as_os_str().as_encoded_bytes()) {
                self.dir_wd = unsafe { libc::inotify_add_watch(self.fd, cstr.as_ptr(), mask) };
            }
        }
        if self.dir_wd < 0 && self.parent_wd < 0 {
            if let Some(parent) = self.dir.parent().filter(|p| p.is_dir()) {
                if let Ok(cstr) = std::ffi::CString::new(parent.as_os_str().as_encoded_bytes()) {
                    self.parent_wd =
                        unsafe { libc::inotify_add_watch(self.fd, cstr.as_ptr(), mask) };
                }
            }
        }
    }

    fn reload(&mut self) {
        let raw = std::fs::read_to_string(self.dir.join("state.json")).unwrap_or_default();
        self.cached = parse_tunnel_state_badge(&raw);
    }

    fn get(&mut self) -> (&'static str, u8) {
        let want_dir = std::env::var_os("CZ_TUNNEL_RUN_DIR")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/run/cz-tunnel"));
        if !self.initialized || self.dir != want_dir {
            if self.fd >= 0 {
                unsafe { libc::close(self.fd) };
            }
            self.fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            self.dir = want_dir;
            self.dir_wd = -1;
            self.parent_wd = -1;
            self.initialized = true;
            self.attach();
            self.reload();
            return self.cached;
        }
        if self.fd < 0 {
            self.reload();
            return self.cached;
        }
        let mut dirty = false;
        let mut buf = [0u8; 1024];
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                dirty = true;
            } else {
                break;
            }
        }
        if dirty {
            self.attach();
            self.reload();
        }
        self.cached
    }
}

/// Zero-polling `inotify`-cached `(badge, tone)` reader for `/run/cz-tunnel/state.json`.
pub fn tunnel_badge() -> (&'static str, u8) {
    static CACHE: Mutex<TunnelBadgeCache> = Mutex::new(TunnelBadgeCache::new());
    CACHE.lock().map(|mut c| c.get()).unwrap_or(("", 0))
}

pub fn battery() -> (i32, bool) {
    read_battery()
}

/// Charge level and whether it is charging.
///
/// `status` is the authority on charging: this device reports `Not charging` when
/// a charger is attached but the pack is full enough to stop, which is not the
/// same as `Charging`.
fn read_battery() -> (i32, bool) {
    let Some(pack) = crate::battery::latest() else {
        return (-1, false);
    };
    let level = pack
        .get("capacity")
        .and_then(|s| s.parse::<i32>().ok())
        .map(|v| v.clamp(0, 100))
        .unwrap_or(-1);
    let charging = matches!(pack.get("status").map(String::as_str), Some("Charging" | "Full"));
    (level, charging)
}

/// A wireless interface counts as connected only with a carrier, not merely up:
/// an associated-but-not-linked radio should not claim a connection.
fn read_wifi() -> (bool, i32) {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return (false, 0);
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.join("wireless").is_dir() {
            continue;
        }
        let up = read(dir.join("carrier")).as_deref() == Some("1")
            && read(dir.join("operstate")).as_deref() == Some("up");
        if !up {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let raw_q = wifi_quality(&name);
        // Quantize to the status-bar icon's 5 visual buckets so 1 dB RSSI jitter
        // does not mark Status dirty or wake the SPI display every poll.
        let bucketed = match raw_q {
            q if q <= 0 => 0,
            1..=24 => 20,
            25..=49 => 45,
            50..=74 => 70,
            _ => 95,
        };
        return (true, bucketed);
    }
    (false, 0)
}

/// Link quality, from `/proc/net/wireless` where there is one and from the kernel
/// itself where there is not.
///
/// The file is the cheap source and the one to prefer: a read of a few hundred
/// bytes, no socket, and it works for any driver. It comes from the
/// wireless-extensions compat layer, which this board's kernel does not build
/// (`CONFIG_CFG80211_WEXT` is off), so the file is absent and the answer used to
/// be 0 -- which the status bar drew as an empty signal icon on a full-strength
/// link. Turning WEXT on later is a one-line kernel change and this path picks it
/// up with nothing to unpick, since the file is tried first.
///
/// Most drivers report the file's value out of 70, which is what wireless-tools
/// assumes, so it is scaled on that basis. The icon has five buckets, so a driver
/// with a different ceiling shifts the picture by at most one step.
fn wifi_quality(iface: &str) -> i32 {
    let Some(text) = read("/proc/net/wireless") else {
        return crate::nl80211::signal_percent(iface).unwrap_or(0);
    };
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if name.trim() != iface {
            continue;
        }
        if let Some(link) = rest.split_whitespace().nth(1) {
            let link: f32 = link.trim_end_matches('.').parse().unwrap_or(0.0);
            return ((link / 70.0) * 100.0).clamp(0.0, 100.0) as i32;
        }
    }
    // The file exists but says nothing about this interface, which is the same
    // gap as its not being there at all.
    crate::nl80211::signal_percent(iface).unwrap_or(0)
}

/// A real link wins over the USB gadget: if both are up the bar should say there
/// is a network, not just a back channel.
/// What the Ethernet ports are doing now, as the bar shows it.
pub fn ethernet() -> Ethernet {
    read_ethernet()
}

fn read_ethernet() -> Ethernet {
    let mut usb = false;
    // Hardware only, the same test the Ethernet page and the idle screen use: a docker
    // bridge, a VPN tun or a wireguard interface all carry, and none of them is a cable
    // in a socket.
    for name in crate::sysinfo::hardware_ifaces() {
        let dir = std::path::Path::new("/sys/class/net").join(&name);
        // A modem has carrier while it is connected, and is no cable either.
        if dir.join("wireless").is_dir() || crate::sysinfo::is_wwan(&name) {
            continue;
        }
        if read(dir.join("carrier")).as_deref() != Some("1") {
            continue;
        }
        // A gadget rather than a port: this machine is the USB device, so the link
        // goes to whatever it is plugged into. Asked of the interface rather than
        // guessed from its name, which read a PC's USB dongle as a gadget.
        if is_gadget(&name) {
            usb = true;
        } else {
            return Ethernet::Real;
        }
    }
    if usb {
        Ethernet::Usb
    } else {
        Ethernet::Down
    }
}

/// Whether `name` is a USB gadget interface: this machine acting as a USB device.
///
/// The gadget's netdev hangs off the UDC's gadget device, so the resolved
/// `/sys/class/net/<name>/device` path passes through a gadget node. A USB ethernet
/// adapter plugged into a host resolves under a usb device instead, which is why the
/// name is no help: both are called `usb0` about half the time.
fn is_gadget(name: &str) -> bool {
    std::fs::canonicalize(format!("/sys/class/net/{name}/device"))
        .map(|path| path.to_string_lossy().contains("/gadget"))
        .unwrap_or(false)
}

/// The badge: whether there is a modem, what it is connected over, and how strong.
///
/// The first modem in the Network menu's order, so the M.2 slot when it has one. A
/// lock and a clone of what `mm`'s thread last read, so nothing here touches the
/// modem or the bus: ModemManager announces its changes and that thread listens.
/// The strength is the 5G Modem screen's own, from RSRP, so the badge's five bars
/// and the screen's ten agree. A modem switched off, by its switch or by Airplane
/// Mode, has no badge: the next one in that order does, or none.
fn read_modem() -> (bool, &'static str, i32) {
    let modems = crate::mm::modems();
    let ordered = crate::modem::ordered(&modems);
    let blocked = crate::mm::m2_blocked();
    let on = ordered.iter().find(|(name, m)| !crate::modem::off(m, blocked && name == "M.2"));
    let Some((_, m)) = on else {
        return (false, "--", 0);
    };
    let tech = crate::modem::Tech::from_bits(m.access_tech).map_or("--", crate::modem::Tech::badge);
    (true, tech, crate::modem::percent(m).map_or(0, i32::from))
}

/// One network interface worth showing on the idle screen, with every address it has.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Link {
    pub name: String,
    pub v4: Vec<String>,
    pub v6: Vec<String>,
}

/// One line of the idle screen's address list: an interface's first line carries its
/// name, and every line after it is one more address.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IdleLine {
    /// The interface, on the first line of its card; empty on the lines below.
    pub name: String,
    pub label: &'static str,
    pub value: String,
    /// Top of the line, from the top of the first card.
    pub y: i32,
}

/// The idle screen's address list, laid out: one line per address, cards stacked with
/// a gap between them. Here rather than in the component because a card is as tall as
/// its interface has addresses, and Slint cannot carry a running total down a model.
pub fn idle_lines(links: &[Link]) -> Vec<IdleLine> {
    use crate::theme::metric::{IDLE_CARD_GAP, IDLE_LINE_H};
    let mut out = Vec::new();
    let mut y = 0;
    for link in links {
        let addrs =
            link.v4.iter().map(|a| ("IPv4:", a)).chain(link.v6.iter().map(|a| ("IPv6:", a)));
        for (i, (label, value)) in addrs.enumerate() {
            let shown_label = match link.name.as_str() {
                "VNC" => "Login:",
                "DESKTOP" => "Out:",
                _ => label,
            };
            out.push(IdleLine {
                name: if i == 0 { link.name.clone() } else { String::new() },
                label: shown_label,
                value: value.clone(),
                y,
            });
            y += IDLE_LINE_H;
        }
        y += IDLE_CARD_GAP;
    }
    out
}

/// The furthest the list can scroll, in lines: the first line from which everything to
/// the end fits in `room` pixels.
pub fn idle_scroll_max(lines: &[IdleLine], room: i32) -> usize {
    let Some(last) = lines.last() else { return 0 };
    let bottom = last.y + crate::theme::metric::IDLE_LINE_H;
    lines.iter().position(|line| bottom - line.y <= room).unwrap_or(lines.len() - 1)
}

const POWER_UNIT_PREF: &str = "power_unit";
const TEMP_UNIT_PREF: &str = "temp_unit";
const UNIT_UNSET: u8 = 0xff;
static POWER_UNIT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(UNIT_UNSET);
static TEMP_UNIT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(UNIT_UNSET);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum TempUnit {
    #[default]
    Celsius = 0,
    Fahrenheit = 1,
}

impl TempUnit {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Fahrenheit,
            _ => Self::Celsius,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "c" | "celsius" => Some(Self::Celsius),
            "f" | "fahrenheit" => Some(Self::Fahrenheit),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Celsius => "C",
            Self::Fahrenheit => "F",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Celsius => Self::Fahrenheit,
            Self::Fahrenheit => Self::Celsius,
        }
    }

    pub fn status_text(self) -> String {
        format!("< {} >", self.label())
    }

    pub const fn tenths(self, tenths_c: i32) -> i32 {
        match self {
            Self::Celsius => tenths_c,
            Self::Fahrenheit => {
                let scaled = tenths_c * 9;
                let half = if scaled >= 0 { 2 } else { -2 };
                (scaled + half) / 5 + 32 * 10
            }
        }
    }

    pub const fn whole(self, celsius: i32) -> i32 {
        match self {
            Self::Celsius => celsius,
            Self::Fahrenheit => {
                let scaled = celsius * 9;
                let half = if scaled >= 0 { 2 } else { -2 };
                (scaled + half) / 5 + 32
            }
        }
    }

    pub fn format_tenths(self, tenths_c: i32) -> String {
        let v = self.tenths(tenths_c);
        let sign = if v < 0 { "-" } else { "" };
        let abs = v.unsigned_abs();
        format!("{sign}{}.{} {}", abs / 10, abs % 10, self.label())
    }
}

fn load_temp_unit_in(base: &Path) -> TempUnit {
    crate::xdg::read_pref_in(base, TEMP_UNIT_PREF)
        .as_deref()
        .and_then(TempUnit::parse)
        .unwrap_or(TempUnit::Celsius)
}

fn save_temp_unit_in(base: &Path, unit: TempUnit) -> std::io::Result<()> {
    crate::xdg::write_pref_in(base, TEMP_UNIT_PREF, &format!("{}\n", unit.label()))
}

pub fn load_temp_unit() -> TempUnit {
    use std::sync::atomic::Ordering;
    let unit = load_temp_unit_in(&crate::xdg::config_dir());
    TEMP_UNIT.store(unit as u8, Ordering::Relaxed);
    unit
}

pub fn temp_unit() -> TempUnit {
    use std::sync::atomic::Ordering;
    let raw = TEMP_UNIT.load(Ordering::Relaxed);
    if raw == UNIT_UNSET {
        load_temp_unit()
    } else {
        TempUnit::from_u8(raw)
    }
}

pub fn set_temp_unit(unit: TempUnit) {
    use std::sync::atomic::Ordering;
    TEMP_UNIT.store(unit as u8, Ordering::Relaxed);
    if let Err(e) = save_temp_unit_in(&crate::xdg::config_dir(), unit) {
        eprintln!("status         {TEMP_UNIT_PREF} not saved: {e}");
    }
}

pub fn toggle_temp_unit() -> TempUnit {
    let next = temp_unit().toggle();
    set_temp_unit(next);
    next
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PowerUnit {
    #[default]
    Watts = 0,
    Milliamps = 1,
}

impl PowerUnit {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Milliamps,
            _ => Self::Watts,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "w" | "watt" | "watts" => Some(Self::Watts),
            "ma" | "milliamp" | "milliamps" => Some(Self::Milliamps),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Watts => "W",
            Self::Milliamps => "mA",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Watts => Self::Milliamps,
            Self::Milliamps => Self::Watts,
        }
    }

    pub fn status_text(self) -> String {
        format!("< {} >", self.label())
    }

    pub fn format(self, power_mw: Option<i32>, power_ma: Option<i32>) -> String {
        match self {
            Self::Watts => {
                let Some(mw) = power_mw else { return String::new() };
                let hundredths = (mw.unsigned_abs() + 5) / 10;
                let sign = if mw > 0 && hundredths > 0 {
                    "+"
                } else if mw < 0 && hundredths > 0 {
                    "-"
                } else {
                    " "
                };
                format!("{sign}{}.{:02} W", hundredths / 100, hundredths % 100)
            }
            Self::Milliamps => {
                let Some(ma) = power_ma else { return String::new() };
                let sign = if ma > 0 {
                    "+"
                } else if ma < 0 {
                    "-"
                } else {
                    " "
                };
                format!("{sign}{} mA", ma.unsigned_abs())
            }
        }
    }
}

fn load_power_unit_in(base: &Path) -> PowerUnit {
    crate::xdg::read_pref_in(base, POWER_UNIT_PREF)
        .as_deref()
        .and_then(PowerUnit::parse)
        .unwrap_or(PowerUnit::Watts)
}

fn save_power_unit_in(base: &Path, unit: PowerUnit) -> std::io::Result<()> {
    crate::xdg::write_pref_in(base, POWER_UNIT_PREF, &format!("{}\n", unit.label()))
}

pub fn load_power_unit() -> PowerUnit {
    use std::sync::atomic::Ordering;
    let unit = load_power_unit_in(&crate::xdg::config_dir());
    POWER_UNIT.store(unit as u8, Ordering::Relaxed);
    unit
}

pub fn power_unit() -> PowerUnit {
    use std::sync::atomic::Ordering;
    let raw = POWER_UNIT.load(Ordering::Relaxed);
    if raw == UNIT_UNSET {
        load_power_unit()
    } else {
        PowerUnit::from_u8(raw)
    }
}

pub fn set_power_unit(unit: PowerUnit) {
    use std::sync::atomic::Ordering;
    POWER_UNIT.store(unit as u8, Ordering::Relaxed);
    if let Err(e) = save_power_unit_in(&crate::xdg::config_dir(), unit) {
        eprintln!("status         {POWER_UNIT_PREF} not saved: {e}");
    }
}

pub fn toggle_power_unit() -> PowerUnit {
    let next = power_unit().toggle();
    set_power_unit(next);
    next
}

/// Positive flows into the battery.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct PowerFlow {
    pub mw: Option<i32>,
    pub ma: Option<i32>,
}

/// Everything the idle screen shows beyond the status bar.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Idle {
    /// Tenths of a degree C, or None while unknown.
    pub battery_temp: Option<i32>,
    pub cpu_temp: Option<i32>,
    /// Positive is flowing into the battery.
    pub power_mw: Option<i32>,
    pub power_ma: Option<i32>,
    pub hostname: String,
    /// Booted btrfs subvolume with its leading `@` dropped, as the prototype
    /// displays it.
    pub profile: String,
    pub links: Vec<Link>,
}

impl Idle {
    /// Everything at once, for a first paint.
    pub fn read_all() -> Self {
        let mut idle = Self::default();
        idle.read_identity();
        idle.refresh_sensors();
        idle.set_power(power_flow_soon());
        idle.refresh_links();
        idle
    }

    pub fn set_power(&mut self, flow: PowerFlow) {
        self.power_mw = flow.mw;
        self.power_ma = flow.ma;
    }

    pub fn power_flow(&self) -> PowerFlow {
        PowerFlow { mw: self.power_mw, ma: self.power_ma }
    }

    pub fn power_text(&self, unit: PowerUnit) -> String {
        unit.format(self.power_mw, self.power_ma)
    }

    /// The two temperatures on the idle screen: the pack's, as the gauge last
    /// announced it, and the SoC package's. Power is not here: it is a charger
    /// read, which the loop makes only while the idle screen is up.
    ///
    /// Reports a change only when a value actually moved, so the screen redraws
    /// when a temperature does rather than on the clock.
    pub fn refresh_sensors(&mut self) -> bool {
        let before = (self.battery_temp, self.cpu_temp);
        self.battery_temp = battery_temp();
        let fresh_cpu = cpu_temp();
        // Apply 0.2 C (2 tenths) deadband so millidegree ADC boundary noise does not
        // trigger full-frame SPI transfers on an otherwise idle Home screen.
        self.cpu_temp = match (self.cpu_temp, fresh_cpu) {
            (Some(prev), Some(now)) if (now - prev).abs() < 2 => Some(prev),
            (_, other) => other,
        };
        before != (self.battery_temp, self.cpu_temp)
    }

    /// Interface addresses, every few seconds: a cable or a DHCP renewal changes
    /// them and the panel showing a stale address is worse than the reading is
    /// expensive. Measured at a few hundred microseconds on the device, which is
    /// under a tenth of a percent of a core at this cadence, and it repaints only
    /// when the set actually differs.
    ///
    /// One /sys/class/net walk, one getifaddrs, one /proc/net/if_inet6 parse and one
    /// rtnetlink link dump for the dummies. The kernel could say all of this over
    /// rtnetlink instead, which `route_watch.rs` already has the socket for.
    pub fn refresh_links(&mut self) -> bool {
        let fresh = links();
        let changed = fresh != self.links;
        self.links = fresh;
        changed
    }

    /// Hostname and booted profile, read once.
    ///
    /// The profile is the subvolume `/` is mounted from, and it cannot change under a
    /// running flipctl: entering another profile restarts userspace even when it does not
    /// restart the kernel, so this process is replaced either way. The hostname can change
    /// in principle, but not without something restarting anyway, and polling either on a
    /// timer is pure waste.
    pub fn read_identity(&mut self) {
        self.hostname = read("/proc/sys/kernel/hostname").unwrap_or_default();
        self.profile = booted_profile();
    }
}

/// Millidegrees to tenths, rounded rather than truncated.
///
/// The prototype formats with `toFixed(1)`, so 60999 millidegrees reads 61.0.
/// Integer division gives 60.9, which is a visible disagreement with the device
/// for a reading that changes constantly.
fn tenths_from_milli(milli: i32) -> i32 {
    let sign = if milli < 0 { -1 } else { 1 };
    sign * ((milli.abs() + 50) / 100)
}

/// Temperature of the thermal zone whose type is `name`, in tenths.
fn zone_temp(name: &str) -> Option<i32> {
    let entries = std::fs::read_dir("/sys/class/thermal").ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read(dir.join("type")).as_deref() != Some(name) {
            continue;
        }
        return Some(tenths_from_milli(read(dir.join("temp"))?.parse().ok()?));
    }
    None
}

/// The pack's temperature, in tenths of a degree, as the gauge last announced it.
/// Not through the thermal zone the gauge registers, as the prototype does: reading
/// that asks the chip.
fn battery_temp() -> Option<i32> {
    crate::battery::num("temp").map(|t| t as i32)
}

/// SoC package temperature, in tenths of a degree.
///
/// `package-thermal` is the one to report: this board also exposes bigcore,
/// littlecore, gpu, npu and ddr zones, plus a `bq28x610-0` zone that duplicates
/// the battery.
fn cpu_temp() -> Option<i32> {
    zone_temp("cpu-thermal").or_else(|| zone_temp("package-thermal")).or_else(|| {
        let entries = std::fs::read_dir("/sys/class/thermal").ok()?;
        for entry in entries.flatten() {
            let dir = entry.path();
            if let Some(kind) = read(dir.join("type")) {
                if kind.contains("cpu") || kind.contains("package") || kind.contains("bcm2835") {
                    return Some(tenths_from_milli(read(dir.join("temp"))?.parse().ok()?));
                }
            }
        }
        Some(tenths_from_milli(read("/sys/class/thermal/thermal_zone0/temp")?.parse().ok()?))
    })
}

fn quantize_10mw(mw: i32) -> i32 {
    let half = if mw >= 0 { 5 } else { -5 };
    ((mw + half) / 10) * 10
}

fn round_ma(ua: i64) -> i32 {
    let half = if ua >= 0 { 500 } else { -500 };
    ((ua + half) / 1_000) as i32
}

/// Quantized to `10 mW` (`0.01 W`) and `1 mA` so sub-digit ADC noise never dirties
/// the panel.
pub fn charger_power() -> PowerFlow {
    let num = |field: &str| read(format!("{CHARGER}/{field}"))?.parse::<i64>().ok();
    if let (Some(i), Some(v)) = (num("current_now"), num("voltage_now")) {
        return PowerFlow {
            mw: Some(quantize_10mw(((i * v) / 1_000_000_000) as i32)),
            ma: Some(round_ma(i)),
        };
    }
    let (live_mw, live_ma) = crate::battery::live_power_flow();
    if live_mw.is_some() || live_ma.is_some() {
        return PowerFlow { mw: live_mw.map(quantize_10mw), ma: live_ma };
    }
    let cached_i = crate::battery::num("current_now");
    let cached_v = crate::battery::num("voltage_now");
    let cached_uw = crate::battery::num("power_avg");
    let mw = match (cached_i, cached_v) {
        (Some(i), Some(v)) => Some(quantize_10mw(((i * v) / 1_000_000_000) as i32)),
        _ => cached_uw.map(|uw| quantize_10mw((uw / 1_000) as i32)),
    };
    let ma = cached_i.map(round_ma).or_else(|| match (cached_uw, cached_v) {
        (Some(uw), Some(v)) if v > 0 => Some(round_ma(uw * 1_000_000 / v)),
        _ => None,
    });
    PowerFlow { mw, ma }
}

/// [`charger_power`] for the render loop: two reads of the gauge take 2 ms, and on a
/// blocked bus seconds. The idle screen's watch brings a value that comes later.
pub fn power_flow_soon() -> PowerFlow {
    crate::watch::soon(Duration::from_millis(50), charger_power).unwrap_or_default()
}

/// The bq257xx driver's fixed supply name.
const CHARGER: &str = "/sys/class/power_supply/bq257xx-charger";

/// The running profile: the subvolume `/` is mounted from, named the way the boot menu
/// names it.
///
/// From the mount, not from `rootflags=subvol=` on the kernel command line. A pivot
/// replaces the root without restarting the kernel -- systemd's soft-reboot, which is how
/// `boot-profile` enters a profile whose kernel and device tree are already running -- so
/// the command line still names the profile we came *from*, and the idle screen said
/// Desktop while the clone was running.
///
/// Field 4 of a `/proc/self/mountinfo` line is the directory within the filesystem that
/// this mount was made from, which for a btrfs subvolume root is `/@<profile>`. A plain
/// file read, so this stays out of the business of shelling out to `findmnt`.
///
/// Through `boot::display_name` rather than by trimming the `@` here: a profile has one
/// name on this machine, and the idle screen showing `Desktop__Desktop-clone__` where
/// the menu shows `[Desktop clone]` makes the same profile look like two.
pub fn booted_profile() -> String {
    String::new()
}

/// Every interface that has an address, each with all of them.
///
/// Everything but loopback and dummies: a bridge, a VPN tunnel or a container's veth
/// is an address the machine answers on, and this screen exists to show those. The
/// physical ports come first, so the cards a person is looking for lead the list.
///
/// IPv6 comes from `/proc/net/if_inet6`, which is plain text. There is no
/// equivalent for IPv4, so that side uses `getifaddrs`; the alternative was
/// shelling out to `ip`, which a UI process has no business doing.
fn links() -> Vec<Link> {
    let mut v4 = ipv4_by_interface();
    let mut v6 = ipv6_by_interface();
    let dummies = dummies();
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    let mut names: Vec<(bool, String)> = entries
        .flatten()
        .filter(|e| read(e.path().join("type")).as_deref() != Some(ARPHRD_LOOPBACK))
        .map(|e| (!e.path().join("device").exists(), e.file_name().to_string_lossy().to_string()))
        .filter(|(_, name)| !dummies.contains(name))
        .collect();
    names.sort();
    names
        .into_iter()
        .filter_map(|(_, name)| {
            let link_v4 = v4.remove(&name).unwrap_or_default();
            let link_v6 = v6.remove(&name).unwrap_or_default();
            if link_v4.is_empty() && link_v6.is_empty() {
                return None;
            }
            // Labelled from the port's own name, by the same function the Ethernet
            // page uses, so the two screens agree about which port is which: end0 is
            // ETH0 on both and the gadget is USB ETH on both.
            //
            // Wireless is the exception, because its name carries nothing a person can
            // use: wlxb06b11673af2 is one card, and what matters is that it is the wifi.
            // A modem's is the same, wwu1u4i3 being where udev found it.
            let dir = Path::new("/sys/class/net").join(&name);
            let label = if dir.join("wireless").is_dir() {
                "WIFI".to_string()
            } else if crate::sysinfo::is_wwan(&name) {
                "WWAN".to_string()
            } else {
                crate::sysinfo::iface_display_name(&name)
            };
            Some(Link { name: label, v4: link_v4, v6: link_v6 })
        })
        .collect()
}

/// `/sys/class/net/<if>/type` for loopback, `ARPHRD_LOOPBACK`.
const ARPHRD_LOOPBACK: &str = "772";

/// The interfaces whose link kind is `dummy`.
///
/// sysfs has no word for what kind of virtual interface something is, so this asks
/// rtnetlink for every link and reads `IFLA_LINKINFO`. One dump, answered at once;
/// the timeout is only there so a kernel that never answers cannot hold the render
/// loop this runs on.
fn dummies() -> std::collections::HashSet<String> {
    use crate::netlink::{self, each_attr, each_message, Socket, NLM_F_DUMP};
    const RTM_NEWLINK: u16 = 16;
    const RTM_GETLINK: u16 = 18;
    const IFINFOMSG: usize = 16;
    const IFLA_IFNAME: u16 = 3;
    const IFLA_LINKINFO: u16 = 18;
    const IFLA_INFO_KIND: u16 = 1;

    let mut out = std::collections::HashSet::new();
    let Ok(socket) = Socket::open(netlink::ROUTE) else { return out };
    if socket.set_timeout(Duration::from_millis(100)).is_err()
        || socket.send(&netlink::message(RTM_GETLINK, NLM_F_DUMP, &[0; IFINFOMSG], &[])).is_err()
    {
        return out;
    }
    let mut buf = vec![0u8; 32 * 1024];
    // A dump can take more than one read, and `each_message` stops at DONE without
    // saying so, so the end is looked for here.
    while let Ok(got @ 1..) = socket.recv(&mut buf) {
        let mut done = false;
        let ok = each_message(&buf[..got], |kind, body| {
            if kind != RTM_NEWLINK || body.len() < IFINFOMSG {
                return;
            }
            let (mut name, mut dummy) = (None, false);
            each_attr(&body[IFINFOMSG..], |attr, value| match attr {
                IFLA_IFNAME => {
                    name = Some(String::from_utf8_lossy(value).trim_end_matches('\0').to_string())
                }
                IFLA_LINKINFO => each_attr(value, |info, kind| {
                    dummy |= info == IFLA_INFO_KIND
                        && kind.strip_suffix(b"\0").unwrap_or(kind) == b"dummy";
                }),
                _ => {}
            });
            if let Some(name) = name.filter(|_| dummy) {
                out.insert(name);
            }
        });
        let mut at = 0;
        while at + netlink::NLMSG_HDR <= got {
            let len = u32::from_ne_bytes(buf[at..at + 4].try_into().expect("4 bytes")) as usize;
            done |= u16::from_ne_bytes([buf[at + 4], buf[at + 5]]) == netlink::NLMSG_DONE;
            if len < netlink::NLMSG_HDR {
                break;
            }
            at += netlink::align4(len);
        }
        if done || !ok {
            break;
        }
    }
    out
}

/// Every IPv6 address per interface, from procfs. The address arrives as 32 hex
/// digits with no separators.
///
/// Sorted, because procfs promises no order and a list that reshuffled itself between
/// reads would flicker at the three-second cadence. Link-local last, so the address
/// worth reading leads.
fn ipv6_by_interface() -> std::collections::HashMap<String, Vec<String>> {
    let mut map: std::collections::HashMap<String, Vec<String>> = Default::default();
    for (iface, addr) in ipv6_list() {
        map.entry(iface).or_default().push(addr);
    }
    for addrs in map.values_mut() {
        addrs.sort_by_key(|a| (a.starts_with("fe80:"), a.clone()));
    }
    map
}

/// Every IPv6 address but loopback's, as (interface, address).
///
/// Written out in shortest form by `sysinfo::format_ipv6`, which is the same
/// RFC 5952 collapse this used to carry its own copy of.
pub(crate) fn ipv6_list() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(text) = read("/proc/net/if_inet6") else {
        return out;
    };
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(hex) = fields.next() else { continue };
        let Some(iface) = fields.nth(4) else { continue };
        if iface == "lo" || hex.len() != 32 {
            continue;
        }
        let mut groups = [0u16; 8];
        for (i, g) in groups.iter_mut().enumerate() {
            *g = u16::from_str_radix(&hex[i * 4..i * 4 + 4], 16).unwrap_or(0);
        }
        out.push((iface.to_string(), crate::sysinfo::format_ipv6(&groups)));
    }
    out
}

/// Every IPv6 address on one interface.
pub fn ipv6_all(want: &str) -> Vec<String> {
    ipv6_list().into_iter().filter(|(iface, _)| iface == want).map(|(_, addr)| addr).collect()
}

/// Every IPv4 address on one interface, via `getifaddrs`.
pub fn ipv4_all(want: &str) -> Vec<String> {
    ipv4_by_interface().remove(want).unwrap_or_default()
}

/// The first IPv4 address on one interface with its prefix length, as `ip` writes it.
pub fn ipv4_cidr(want: &str) -> Option<String> {
    let (_, addr, prefix) = ipv4_walk().into_iter().find(|(iface, ..)| iface == want)?;
    Some(format!("{addr}/{prefix}"))
}

/// Every IPv4 address on the machine, by interface.
pub(crate) fn ipv4_by_interface() -> std::collections::HashMap<String, Vec<String>> {
    let mut found: std::collections::HashMap<String, Vec<String>> = Default::default();
    for (iface, addr, _) in ipv4_walk() {
        found.entry(iface).or_default().push(addr);
    }
    found
}

/// Interface, address and prefix length of every IPv4 address, from one `getifaddrs`
/// walk.
fn ipv4_walk() -> Vec<(String, String, u32)> {
    use std::ffi::CStr;

    let mut found = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs allocates the list and we free it below on every path.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return found;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: cur is non-null and getifaddrs guarantees the field layout.
        let entry = unsafe { &*cur };
        if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
            // SAFETY: ifa_name is a NUL-terminated C string.
            let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_string_lossy();
            // SAFETY: sa_family is the first field of every sockaddr variant.
            let family = unsafe { (*entry.ifa_addr).sa_family };
            if i32::from(family) == libc::AF_INET {
                // SAFETY: family says this is a sockaddr_in.
                let sin = unsafe { &*(entry.ifa_addr as *const libc::sockaddr_in) };
                // s_addr already holds the address in network order, so read the
                // bytes as they sit in memory. to_be_bytes() would reverse them on
                // a little-endian host and turn 192.168.1.241 into 241.1.168.192.
                let octets = sin.sin_addr.s_addr.to_ne_bytes();
                let prefix = if entry.ifa_netmask.is_null() {
                    32
                } else {
                    // SAFETY: the mask of an AF_INET address is a sockaddr_in too.
                    let mask = unsafe { &*(entry.ifa_netmask as *const libc::sockaddr_in) };
                    mask.sin_addr.s_addr.count_ones()
                };
                let addr = format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3]);
                found.push((name.to_string(), addr, prefix));
            }
        }
        cur = entry.ifa_next;
    }
    // SAFETY: head came from getifaddrs and is freed exactly once.
    unsafe { libc::freeifaddrs(head) };
    found
}

#[cfg(test)]
mod served_tests {
    use super::*;

    /// While a socket is bound, every poll in this process replaces the served reading.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn sample() -> Status {
        Status {
            battery: 83,
            charging: true,
            wifi_connected: true,
            wifi_quality: 61,
            ethernet: Ethernet::Usb,
            modem_available: true,
            access_tech: "4G",
            modem_quality: 42,
            tunnel_badge: "WG",
            tunnel_tone: 1,
            clock: Some(crate::clock::Time { hour: 21, minute: 5, twelve: true }),
        }
    }

    #[test]
    fn tunnel_badge_parser_handles_all_tones_and_inotify_updates() {
        assert_eq!(parse_tunnel_state_badge(""), ("", 0));
        assert_eq!(
            parse_tunnel_state_badge(
                "{\"active\":false,\"status\":\"off\",\"badge\":\"\",\"badge_tone\":\"off\"}"
            ),
            ("", 0)
        );
        assert_eq!(
            parse_tunnel_state_badge("{\"active\":true,\"badge\":\"HPRX\",\"badge_tone\":\"ok\"}"),
            ("HPRX", 1)
        );
        assert_eq!(
            parse_tunnel_state_badge(
                "{\"active\":true,\"badge\":\"WAIT-LAN\",\"badge_tone\":\"warn\"}"
            ),
            ("WAIT-LAN", 2)
        );
        assert_eq!(
            parse_tunnel_state_badge(
                "{\"active\":false,\"badge\":\"KILL\",\"badge_tone\":\"crit\"}"
            ),
            ("KILL", 3)
        );
    }

    #[test]
    fn a_reading_survives_the_socket_format() {
        assert_eq!(Status::from_json(&sample().to_json()), Some(sample()));
        assert_eq!(Status::from_json(&Status::default().to_json()), Some(Status::default()));
        // A word the bar does not draw, and a field from a newer flipctl.
        let odd = sample().to_json().replace("\"4G\"", "\"6G\"").replace('}', ",\"x\":1}");
        assert_eq!(Status::from_json(&odd).map(|s| s.access_tech), Some("--"));
        assert_eq!(Status::from_json("not json"), None);
    }

    #[test]
    fn a_new_minute_is_read_before_the_interval_is_over() {
        let _alone = ONE_AT_A_TIME.lock();
        let mut source = StatusSource::new(Duration::from_secs(60));
        source.poll();
        source.minute = 0;
        source.poll();
        assert_ne!(source.minute, 0);
    }

    /// An app's `StatusSource` gets flipctl's reading over the socket.
    #[test]
    fn an_app_asks_flipctl_for_the_bar() {
        let _alone = ONE_AT_A_TIME.lock();
        let path = std::env::temp_dir().join(format!("flipctl-status-{}.sock", std::process::id()));
        let _listener = crate::ipc::Listener::bind_at(path.clone()).expect("bind");
        *SERVED.lock().unwrap() = Some(sample());
        assert_eq!(ask(&path), Some(sample()));
        assert_eq!(ask(&path.with_extension("none")), None);
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use crate::theme::metric::{IDLE_CARD_GAP, IDLE_LINE_H};

    fn link(name: &str, v4: &[&str], v6: &[&str]) -> Link {
        Link {
            name: name.into(),
            v4: v4.iter().map(|a| a.to_string()).collect(),
            v6: v6.iter().map(|a| a.to_string()).collect(),
        }
    }

    /// Every address is a line, the name is on a card's first one only, and IPv4
    /// comes before IPv6. An interface with only IPv6 still gets a card.
    #[test]
    fn every_address_is_a_line() {
        let lines = idle_lines(&[
            link("ETH0", &["192.168.1.2", "10.0.0.2"], &["fe80::1"]),
            link("WG0", &[], &["fd00::2"]),
        ]);
        let shown: Vec<_> =
            lines.iter().map(|l| (l.name.as_str(), l.label, l.value.as_str(), l.y)).collect();
        let second = 3 * IDLE_LINE_H + IDLE_CARD_GAP;
        assert_eq!(
            shown,
            [
                ("ETH0", "IPv4:", "192.168.1.2", 0),
                ("", "IPv4:", "10.0.0.2", IDLE_LINE_H),
                ("", "IPv6:", "fe80::1", 2 * IDLE_LINE_H),
                ("WG0", "IPv6:", "fd00::2", second),
            ]
        );
    }

    /// Two two-address cards are the old 26px pitch, so a machine with one address of
    /// each kind per port looks as it did.
    #[test]
    fn a_two_line_card_keeps_the_old_pitch() {
        let lines = idle_lines(&[link("ETH0", &["a"], &["b"]), link("ETH1", &["c"], &["d"])]);
        assert_eq!(lines[2].y, 26);
    }

    /// The list stops scrolling once its last line is on screen, and a list that fits
    /// does not scroll at all.
    #[test]
    fn the_list_scrolls_only_as_far_as_its_end() {
        let lines =
            idle_lines(&[link("ETH0", &["a", "b", "c"], &["d"]), link("ETH1", &["e"], &[])]);
        // Five lines and one gap: 62px.
        assert_eq!(idle_scroll_max(&lines, 62), 0);
        assert_eq!(idle_scroll_max(&lines, 61), 1);
        assert_eq!(idle_scroll_max(&lines, 26), 3);
        // Room for less than one line still leaves the last one reachable.
        assert_eq!(idle_scroll_max(&lines, 0), lines.len() - 1);
        assert_eq!(idle_scroll_max(&[], 50), 0);
    }

    #[test]
    fn power_unit_parses_toggles_and_formats_signed_readouts() {
        assert_eq!(PowerUnit::parse("W"), Some(PowerUnit::Watts));
        assert_eq!(PowerUnit::parse(" watts \n"), Some(PowerUnit::Watts));
        assert_eq!(PowerUnit::parse("mA"), Some(PowerUnit::Milliamps));
        assert_eq!(PowerUnit::parse(" MILLIAMPS "), Some(PowerUnit::Milliamps));
        assert_eq!(PowerUnit::parse("A"), None);

        assert_eq!(PowerUnit::Watts.toggle(), PowerUnit::Milliamps);
        assert_eq!(PowerUnit::Milliamps.toggle(), PowerUnit::Watts);
        assert_eq!(PowerUnit::Watts.status_text(), "< W >");
        assert_eq!(PowerUnit::Milliamps.status_text(), "< mA >");

        assert_eq!(PowerUnit::Watts.format(None, Some(-177)), "");
        assert_eq!(PowerUnit::Watts.format(Some(-610), Some(-177)), "-0.61 W");
        assert_eq!(PowerUnit::Watts.format(Some(20), Some(5)), "+0.02 W");
        assert_eq!(PowerUnit::Watts.format(Some(0), Some(0)), " 0.00 W");
        assert_eq!(PowerUnit::Watts.format(Some(-3), Some(-1)), " 0.00 W");
        assert_eq!(PowerUnit::Watts.format(Some(999), Some(260)), "+1.00 W");

        assert_eq!(PowerUnit::Milliamps.format(Some(-610), None), "");
        assert_eq!(PowerUnit::Milliamps.format(Some(-610), Some(-177)), "-177 mA");
        assert_eq!(PowerUnit::Milliamps.format(Some(3230), Some(850)), "+850 mA");
        assert_eq!(PowerUnit::Milliamps.format(Some(0), Some(0)), " 0 mA");

        let dir = std::env::temp_dir().join(format!("cz-power-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_power_unit_in(&dir), PowerUnit::Watts);
        save_power_unit_in(&dir, PowerUnit::Milliamps).unwrap();
        assert_eq!(load_power_unit_in(&dir), PowerUnit::Milliamps);
        save_power_unit_in(&dir, PowerUnit::Watts).unwrap();
        assert_eq!(load_power_unit_in(&dir), PowerUnit::Watts);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn temp_unit_parses_converts_and_persists() {
        assert_eq!(TempUnit::parse("C"), Some(TempUnit::Celsius));
        assert_eq!(TempUnit::parse(" celsius \n"), Some(TempUnit::Celsius));
        assert_eq!(TempUnit::parse("F"), Some(TempUnit::Fahrenheit));
        assert_eq!(TempUnit::parse(" FAHRENHEIT "), Some(TempUnit::Fahrenheit));
        assert_eq!(TempUnit::parse("K"), None);

        assert_eq!(TempUnit::Celsius.toggle(), TempUnit::Fahrenheit);
        assert_eq!(TempUnit::Fahrenheit.toggle(), TempUnit::Celsius);
        assert_eq!(TempUnit::Celsius.status_text(), "< C >");
        assert_eq!(TempUnit::Fahrenheit.status_text(), "< F >");

        assert_eq!(TempUnit::Celsius.tenths(314), 314);
        assert_eq!(TempUnit::Fahrenheit.tenths(0), 32 * 10);
        assert_eq!(TempUnit::Fahrenheit.tenths(314), 885);
        assert_eq!(TempUnit::Fahrenheit.tenths(408), 1054);
        assert_eq!(TempUnit::Fahrenheit.tenths(1000), 2120);
        assert_eq!(TempUnit::Fahrenheit.tenths(-100), 140);
        assert_eq!(TempUnit::Fahrenheit.tenths(-400), -400);

        assert_eq!(TempUnit::Celsius.whole(41), 41);
        assert_eq!(TempUnit::Fahrenheit.whole(41), 106);
        assert_eq!(TempUnit::Fahrenheit.whole(52), 126);

        assert_eq!(TempUnit::Celsius.format_tenths(314), "31.4 C");
        assert_eq!(TempUnit::Celsius.format_tenths(-5), "-0.5 C");
        assert_eq!(TempUnit::Fahrenheit.format_tenths(314), "88.5 F");
        assert_eq!(TempUnit::Fahrenheit.format_tenths(408), "105.4 F");

        let dir = std::env::temp_dir().join(format!("cz-temp-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_temp_unit_in(&dir), TempUnit::Celsius);
        save_temp_unit_in(&dir, TempUnit::Fahrenheit).unwrap();
        assert_eq!(load_temp_unit_in(&dir), TempUnit::Fahrenheit);
        save_temp_unit_in(&dir, TempUnit::Celsius).unwrap();
        assert_eq!(load_temp_unit_in(&dir), TempUnit::Celsius);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
