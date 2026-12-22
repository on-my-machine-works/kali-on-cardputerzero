// SPDX-License-Identifier: MIT
// Pure-Rust BlueZ (org.bluez) D-Bus GATT Peripheral + Advertising + Agent1 bridge
// using zbus. Runs in an on-demand setsid() worker (`panel --ble-daemon <dir>`)
// sharing the single `panel` executable image (~1 MiB PSS when active, 0 B when BLE is off).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use zbus::fdo::ObjectManager;
use zbus::message::Type as MsgType;
use zbus::names::InterfaceName;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection, MatchRule, MessageStream};

const BASE_UUID_SUFFIX: &str = "-0000-1000-8000-00805f9b34fb";
const ADAPTER_PATH: &str = "/org/bluez/hci0";
const APP_ROOT: &str = "/cz/unleashed/gatt";
const ADV_PATH: &str = "/cz/unleashed/adv";
const BCN_PATH: &str = "/cz/unleashed/bcn";
const AGENT_PATH: &str = "/cz/unleashed/agent";

const RADIO_IDLE_RELEASE_SEC: u64 = 10;
const BEACON_MIN_INTERVAL_MS: u64 = 2000;
pub const DEFAULT_PNP_ID: [u8; 7] = [0x02, 0x83, 0x04, 0x40, 0x57, 0x00, 0x01];

pub fn full_uuid(u: &str) -> String {
    let s = u.trim().to_ascii_lowercase();
    match s.len() {
        4 => format!("0000{s}{BASE_UUID_SUFFIX}"),
        8 => format!("{s}{BASE_UUID_SUFFIX}"),
        _ => s,
    }
}

pub fn short_uuid_of(u: &str) -> String {
    let f = full_uuid(u);
    if f.ends_with(BASE_UUID_SUFFIX) && f.starts_with("0000") && f.len() >= 8 {
        f[4..8].to_string()
    } else {
        f
    }
}

pub fn parse_kv(line: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for part in line.split_whitespace().skip(1) {
        if let Some((k, v)) = part.split_once('=') {
            out.insert(k.to_string(), v.to_string());
        }
    }
    out
}

pub fn hex_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let nib = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(10 + b - b'a'),
            b'A'..=b'F' => Some(10 + b - b'A'),
            _ => None,
        }
    };
    let mut i = 0;
    while i + 1 < bytes.len() {
        let (Some(hi), Some(lo)) = (nib(bytes[i]), nib(bytes[i + 1])) else {
            break;
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

pub fn hex_encode(data: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for &b in data {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedAd {
    pub name: Option<String>,
    pub uuids: Vec<String>,
    pub mfg: HashMap<u16, Vec<u8>>,
    pub service_data: HashMap<String, Vec<u8>>,
    pub appearance: Option<u16>,
}

pub fn parse_ad_structures(hex_str: &str) -> ParsedAd {
    let raw = hex_decode(hex_str);
    let mut ad = ParsedAd::default();
    let mut i = 0usize;
    while i < raw.len() {
        let ln = raw[i] as usize;
        if ln == 0 || i + 1 + ln > raw.len() {
            break;
        }
        let ad_type = raw[i + 1];
        let body = &raw[i + 2..i + 1 + ln];
        match ad_type {
            0x08 | 0x09 => {
                ad.name = Some(String::from_utf8_lossy(body).into_owned());
            }
            0x02 | 0x03 => {
                let mut j = 0;
                while j + 1 < body.len() {
                    let val = u16::from_le_bytes([body[j], body[j + 1]]);
                    ad.uuids.push(full_uuid(&format!("{val:04x}")));
                    j += 2;
                }
            }
            0x06 | 0x07 => {
                let mut j = 0;
                while j + 15 < body.len() {
                    let mut rev = [0u8; 16];
                    for k in 0..16 {
                        rev[k] = body[j + 15 - k];
                    }
                    let h = hex_encode(&rev);
                    ad.uuids.push(format!(
                        "{}-{}-{}-{}-{}",
                        &h[0..8],
                        &h[8..12],
                        &h[12..16],
                        &h[16..20],
                        &h[20..32]
                    ));
                    j += 16;
                }
            }
            0x16 if body.len() >= 2 => {
                let su = full_uuid(&format!("{:04x}", u16::from_le_bytes([body[0], body[1]])));
                ad.service_data.insert(su, body[2..].to_vec());
            }
            0x19 if body.len() >= 2 => {
                ad.appearance = Some(u16::from_le_bytes([body[0], body[1]]));
            }
            0xFF if body.len() >= 2 => {
                let cid = u16::from_le_bytes([body[0], body[1]]);
                ad.mfg.insert(cid, body[2..].to_vec());
            }
            _ => {}
        }
        i += 1 + ln;
    }
    ad
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GattDesc {
    pub handle: u16,
    pub access: u8,
    pub perms: u8,
    pub uuid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GattChar {
    pub decl_handle: u16,
    pub value_handle: u16,
    pub props: u8,
    pub perms: u8,
    pub uuid: String,
    pub cccd: u16,
    pub hid_encrypt: bool,
    pub static_value: Option<Vec<u8>>,
    pub descs: Vec<GattDesc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GattService {
    pub handle: u16,
    pub uuid: String,
    pub short_uuid: String,
    pub primary: bool,
    pub chars: Vec<GattChar>,
}

pub fn enrich_gatt_services(mut services: Vec<GattService>) -> Vec<GattService> {
    let has_hid = services.iter().any(|s| s.short_uuid == "1812");
    let mut dev_info_idx = None;

    for (idx, svc) in services.iter_mut().enumerate() {
        if svc.short_uuid == "180a" {
            dev_info_idx = Some(idx);
        }
        if svc.short_uuid == "1812" {
            for ch in &mut svc.chars {
                let cu = short_uuid_of(&ch.uuid);
                if cu == "2a4b" || cu == "2a4d" {
                    ch.hid_encrypt = true;
                }
            }
        }
    }

    if has_hid {
        let idx = match dev_info_idx {
            Some(i) => i,
            None => {
                services.push(GattService {
                    handle: 0xFF00,
                    uuid: full_uuid("180a"),
                    short_uuid: "180a".to_string(),
                    primary: true,
                    chars: Vec::new(),
                });
                services.len() - 1
            }
        };
        let has_pnp = services[idx]
            .chars
            .iter()
            .any(|c| short_uuid_of(&c.uuid) == "2a50");
        if !has_pnp {
            services[idx].chars.push(GattChar {
                decl_handle: 0xFF01,
                value_handle: 0xFF02,
                props: 0x02,
                perms: 0x00,
                uuid: full_uuid("2a50"),
                cccd: 0,
                hid_encrypt: false,
                static_value: Some(DEFAULT_PNP_ID.to_vec()),
                descs: Vec::new(),
            });
        }
    }
    services
}

pub fn char_flags(props: u8, perms: u8, hid_encrypt: bool) -> Vec<String> {
    let mut flags = Vec::new();
    if (props & 0x02) != 0 {
        flags.push("read".to_string());
        if (perms & 0x05) != 0 || hid_encrypt {
            flags.push("encrypt-read".to_string());
        }
    }
    if (props & 0x04) != 0 {
        flags.push("write-without-response".to_string());
    }
    if (props & 0x08) != 0 {
        flags.push("write".to_string());
    }
    if (props & 0x0C) != 0 && (perms & 0x28) != 0 {
        flags.push("encrypt-write".to_string());
    }
    if (props & 0x10) != 0 {
        flags.push("notify".to_string());
    }
    if (props & 0x20) != 0 {
        flags.push("indicate".to_string());
    }
    if flags.is_empty() {
        flags.push("read".to_string());
    }
    flags
}

pub fn desc_flags(access: u8, perms: u8) -> Vec<String> {
    let mut flags = Vec::new();
    if (access & 0x01) != 0 {
        flags.push("read".to_string());
        if (perms & 0x05) != 0 {
            flags.push("encrypt-read".to_string());
        }
    }
    if (access & 0x06) != 0 {
        flags.push("write".to_string());
        if (perms & 0x28) != 0 {
            flags.push("encrypt-write".to_string());
        }
    }
    if flags.is_empty() {
        flags.push("read".to_string());
    }
    flags
}

pub fn mac_from_dev_path(dev_path: &str) -> String {
    let tail = dev_path.rsplit('/').next().unwrap_or("");
    if tail.starts_with("dev_") && tail.len() == 21 {
        tail[4..].replace('_', ":")
    } else {
        "C6:89:67:45:23:01".to_string()
    }
}

pub fn resolve_peer_mac(
    opt_dev: Option<&str>,
    active_dev_path: &str,
    connected_devs: &BTreeSet<String>,
    fallback_peer: Option<&str>,
) -> (String, String) {
    if let Some(dev) = opt_dev.filter(|s| !s.is_empty()) {
        return (mac_from_dev_path(dev), dev.to_string());
    }
    if !active_dev_path.is_empty() {
        return (
            mac_from_dev_path(active_dev_path),
            active_dev_path.to_string(),
        );
    }
    if let Some(first) = connected_devs.iter().next() {
        return (mac_from_dev_path(first), first.clone());
    }
    if let Some(fb) = fallback_peer.filter(|s| !s.is_empty()) {
        return (fb.to_string(), active_dev_path.to_string());
    }
    ("C6:89:67:45:23:01".to_string(), active_dev_path.to_string())
}

pub fn write_ble_status(dir: &Path, text: &str) {
    let tmp = dir.join("ble.status.tmp");
    let dst = dir.join("ble.status");
    if fs::write(&tmp, format!("{text}\n")).is_ok() {
        let _ = fs::rename(&tmp, &dst);
    }
}

struct RadioClaim {
    sock: Option<UnixStream>,
    fallback_active: bool,
}

impl RadioClaim {
    fn new() -> Self {
        Self {
            sock: None,
            fallback_active: false,
        }
    }

    fn is_active(&self) -> bool {
        self.sock.is_some() || self.fallback_active
    }

    fn ensure_no_builtin_devinfo() {
        let conf = Path::new("/etc/bluetooth/main.conf");
        let Ok(txt) = fs::read_to_string(conf) else {
            return;
        };
        for raw in txt.lines() {
            let ln = raw.trim();
            if ln.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = ln.split_once('=') {
                if k.trim() == "DeviceID" && v.trim().eq_ignore_ascii_case("false") {
                    return;
                }
            }
        }
        let updated = if txt.contains("[General]\n") {
            txt.replacen("[General]\n", "[General]\nDeviceID = false\n", 1)
        } else {
            format!("[General]\nDeviceID = false\n{txt}")
        };
        let tmp = "/tmp/.cz-bt-main.conf";
        if fs::write(tmp, updated).is_ok() {
            let _ = Command::new("sudo")
                .args([
                    "-n",
                    "sh",
                    "-c",
                    "install -m 644 /tmp/.cz-bt-main.conf /etc/bluetooth/main.conf && rm -f /tmp/.cz-bt-main.conf && systemctl restart bluetooth",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::remove_file(tmp);
        }
    }

    fn acquire(&mut self) -> bool {
        if self.is_active() {
            return true;
        }
        Self::ensure_no_builtin_devinfo();
        let uid = unsafe { libc::getuid() };
        let flip_sock = env::var("FLIPCTL_SOCKET")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("/run/user/{uid}/flipctl.sock"));
        if Path::new(&flip_sock).exists() {
            if let Ok(mut s) = UnixStream::connect(&flip_sock) {
                // The answer can wait for the password, when sudo asks for one: the
                // panel gives it two minutes.
                let _ = s.set_read_timeout(Some(Duration::from_secs(140)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(6)));
                let req =
                    b"POST /claim/bt-hid HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n";
                if s.write_all(req).is_ok() {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 512];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let first = String::from_utf8_lossy(&buf);
                    if first.lines().next().is_some_and(|l| l.contains(" 200 ")) {
                        self.sock = Some(s);
                        return true;
                    }
                }
            }
        }
        let ok = Command::new("bluetoothctl")
            .args(["power", "on"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok();
        let _ = Command::new("bluetoothctl")
            .args(["pairable", "on"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if ok {
            self.fallback_active = true;
            return true;
        }
        false
    }

    fn release(&mut self) {
        self.sock = None;
        if self.fallback_active {
            self.fallback_active = false;
            let _ = Command::new("bluetoothctl")
                .args(["power", "off"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[derive(Default)]
struct ReplyInbox {
    lines: Vec<String>,
    connected_peer: Option<String>,
    connecting: bool,
    authenticated: bool,
    negotiated_mtu: u16,
    pending_pin: Option<String>,
    bonded_peers: HashSet<String>,
    running: bool,
}

type SessionReadyCb = Box<dyn Fn(&str) + Send + Sync>;

pub struct BleSockClient {
    writer: Mutex<Option<UnixStream>>,
    op_lock: Mutex<()>,
    inbox: Arc<(Mutex<ReplyInbox>, Condvar)>,
    on_session_ready: Mutex<Option<SessionReadyCb>>,
}

impl BleSockClient {
    pub fn connect(
        sock_path: &Path,
        async_tx: mpsc::Sender<String>,
        stop: &AtomicBool,
    ) -> Option<Arc<Self>> {
        let mut stream_opt = None;
        for _ in 0..40 {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Ok(s) = UnixStream::connect(sock_path) {
                stream_opt = Some(s);
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let mut s = stream_opt?;
        let _ = s.write_all(b"hello cz-ble-bridge\n");
        let read_half = s.try_clone().ok()?;

        let inbox = Arc::new((
            Mutex::new(ReplyInbox {
                running: true,
                ..Default::default()
            }),
            Condvar::new(),
        ));

        let client = Arc::new(Self {
            writer: Mutex::new(Some(s)),
            op_lock: Mutex::new(()),
            inbox: Arc::clone(&inbox),
            on_session_ready: Mutex::new(None),
        });

        let c_reader = Arc::clone(&client);
        thread::Builder::new()
            .name("cz-ble-sock".into())
            .spawn(move || {
                let reader = BufReader::new(read_half);
                for line_res in reader.lines() {
                    let Ok(raw) = line_res else { break };
                    let line = raw.trim().to_string();
                    if line.is_empty() {
                        continue;
                    }
                    c_reader.dispatch_line(line, &async_tx);
                }
                let (lk, cv) = &*c_reader.inbox;
                let mut st = lk.lock().unwrap();
                st.running = false;
                cv.notify_all();
                let _ = async_tx.send("eof".to_string());
            })
            .ok()?;

        Some(client)
    }

    pub fn set_on_session_ready<F>(&self, cb: F)
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        *self.on_session_ready.lock().unwrap() = Some(Box::new(cb));
    }

    fn fire_session_ready(&self, peer: &str) {
        if let Some(cb) = self.on_session_ready.lock().unwrap().as_ref() {
            cb(peer);
        }
    }

    pub fn send_line(&self, line: &str) {
        if let Some(w) = self.writer.lock().unwrap().as_mut() {
            let _ = w.write_all(format!("{line}\n").as_bytes());
        }
    }

    pub fn close(&self) {
        if let Some(w) = self.writer.lock().unwrap().take() {
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
        let (lk, cv) = &*self.inbox;
        let mut st = lk.lock().unwrap();
        st.running = false;
        cv.notify_all();
    }

    pub fn connected_peer(&self) -> Option<String> {
        self.inbox.0.lock().unwrap().connected_peer.clone()
    }

    pub fn is_busy_or_connected(&self) -> bool {
        let st = self.inbox.0.lock().unwrap();
        st.connecting || st.connected_peer.is_some()
    }

    fn dispatch_line(&self, line: String, async_tx: &mpsc::Sender<String>) {
        let head = line.split_whitespace().next().unwrap_or("");
        if matches!(
            head,
            "adv" | "beacon" | "notify" | "indicate" | "disconnected" | "security-request"
        ) {
            if head == "indicate" {
                self.send_line("ack");
            }
            if head == "disconnected" {
                let (lk, cv) = &*self.inbox;
                let mut st = lk.lock().unwrap();
                st.connected_peer = None;
                st.authenticated = false;
                st.negotiated_mtu = 0;
                st.lines.push(line.clone());
                cv.notify_all();
            }
            let _ = async_tx.send(line);
            return;
        }
        let (lk, cv) = &*self.inbox;
        let mut st = lk.lock().unwrap();
        if line.starts_with("pairing passkey enter") {
            st.pending_pin = parse_kv(&line).get("pin").cloned();
        }
        st.lines.push(line);
        cv.notify_all();
    }

    fn wait_for<F>(&self, pred: F, timeout: Duration) -> Option<String>
    where
        F: Fn(&str) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let (lk, cv) = &*self.inbox;
        let mut st = lk.lock().unwrap();
        while st.running {
            if let Some(idx) = st.lines.iter().position(|s| pred(s)) {
                return Some(st.lines.remove(idx));
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next_st, _) = cv.wait_timeout(st, deadline - now).unwrap();
            st = next_st;
        }
        if let Some(idx) = st.lines.iter().position(|s| pred(s)) {
            return Some(st.lines.remove(idx));
        }
        None
    }

    pub fn fetch_gatt(&self) -> Vec<GattService> {
        let _guard = self.op_lock.lock().unwrap();
        {
            let mut st = self.inbox.0.lock().unwrap();
            st.lines.retain(|r| {
                !(r.starts_with("service ")
                    || r.starts_with("char ")
                    || r.starts_with("cccd ")
                    || r.starts_with("desc ")
                    || r == "gatt end")
            });
        }
        self.send_line("gatt");
        let mut services: Vec<GattService> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50));
            let Some(ln) = self.wait_for(
                |s| {
                    s.starts_with("service ")
                        || s.starts_with("char ")
                        || s.starts_with("cccd ")
                        || s.starts_with("desc ")
                        || s == "gatt end"
                },
                rem,
            ) else {
                break;
            };
            if ln == "gatt end" {
                break;
            }
            let kv = parse_kv(&ln);
            let w: Vec<&str> = ln.split_whitespace().collect();
            if w.len() >= 2 && w[0] == "service" {
                let handle = u16::from_str_radix(w[1].trim_start_matches("0x"), 16).unwrap_or(0);
                let raw_u = kv.get("uuid").cloned().unwrap_or_default();
                services.push(GattService {
                    handle,
                    uuid: full_uuid(&raw_u),
                    short_uuid: raw_u.to_ascii_lowercase(),
                    primary: kv.get("primary").map(String::as_str) == Some("1"),
                    chars: Vec::new(),
                });
            } else if w.len() >= 2 && w[0] == "char" {
                if let Some(svc) = services.last_mut() {
                    let decl =
                        u16::from_str_radix(w[1].trim_start_matches("0x"), 16).unwrap_or(0);
                    let vh = kv
                        .get("value")
                        .and_then(|v| u16::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                        .unwrap_or(0);
                    let props = kv
                        .get("props")
                        .and_then(|v| u8::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                        .unwrap_or(0);
                    let perms = kv
                        .get("perms")
                        .and_then(|v| u8::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                        .unwrap_or(0);
                    let u = full_uuid(kv.get("uuid").map(String::as_str).unwrap_or(""));
                    svc.chars.push(GattChar {
                        decl_handle: decl,
                        value_handle: vh,
                        props,
                        perms,
                        uuid: u,
                        cccd: 0,
                        hid_encrypt: false,
                        static_value: None,
                        descs: Vec::new(),
                    });
                }
            } else if w.len() >= 2 && w[0] == "cccd" {
                if let Some(ch) = services.last_mut().and_then(|s| s.chars.last_mut()) {
                    ch.cccd = u16::from_str_radix(w[1].trim_start_matches("0x"), 16).unwrap_or(0);
                }
            } else if w.len() >= 2 && w[0] == "desc" {
                if let Some(ch) = services.last_mut().and_then(|s| s.chars.last_mut()) {
                    let h = u16::from_str_radix(w[1].trim_start_matches("0x"), 16).unwrap_or(0);
                    let access = kv
                        .get("access")
                        .and_then(|v| u8::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                        .unwrap_or(0);
                    let perms = kv
                        .get("perms")
                        .and_then(|v| u8::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                        .unwrap_or(0);
                    let u = full_uuid(kv.get("uuid").map(String::as_str).unwrap_or(""));
                    ch.descs.push(GattDesc {
                        handle: h,
                        access,
                        perms,
                        uuid: u,
                    });
                }
            }
        }
        services
    }

    pub fn ensure_peer(&self, peer_mac: &str, need_auth: bool) -> bool {
        let mut freshly_connected = false;
        let mut freshly_authed = false;
        {
            let _guard = self.op_lock.lock().unwrap();
            let cur_peer = self.inbox.0.lock().unwrap().connected_peer.clone();
            if let Some(cp) = cur_peer.as_deref() {
                if cp != peer_mac {
                    self.send_line("disconnect");
                    let _ = self.wait_for(
                        |s| s.starts_with("disconnected") || s.starts_with("error op=disconnect"),
                        Duration::from_millis(1500),
                    );
                    let mut st = self.inbox.0.lock().unwrap();
                    st.connected_peer = None;
                    st.authenticated = false;
                }
            }
            let is_conn = self.inbox.0.lock().unwrap().connected_peer.is_some();
            if !is_conn {
                self.inbox.0.lock().unwrap().connecting = true;
                self.send_line(&format!("connect addr={peer_mac} addr_type=random"));
                let ans = self.wait_for(
                    |s| s.starts_with("connected ") || s.starts_with("error op=connect"),
                    Duration::from_secs(3),
                );
                self.inbox.0.lock().unwrap().connecting = false;
                let Some(a) = ans else { return false };
                if a.starts_with("error") {
                    return false;
                }
                {
                    let mut st = self.inbox.0.lock().unwrap();
                    st.connected_peer = Some(peer_mac.to_string());
                    st.authenticated = false;
                    st.negotiated_mtu = 185;
                }
                freshly_connected = true;
                self.send_line("mtu 185");
                let _ = self.wait_for(
                    |s| s.starts_with("mtu ") || s.starts_with("error op=mtu"),
                    Duration::from_secs(2),
                );
            }
            let authed = self.inbox.0.lock().unwrap().authenticated;
            if need_auth && !authed && self.authenticate_locked(peer_mac) {
                freshly_authed = true;
            }
        }
        if freshly_connected || freshly_authed {
            self.fire_session_ready(peer_mac);
        }
        true
    }

    pub fn sync_mtu(&self, air_mtu: u16) {
        if air_mtu < 23 {
            return;
        }
        let _guard = self.op_lock.lock().unwrap();
        {
            let mut st = self.inbox.0.lock().unwrap();
            if st.connected_peer.is_none() || st.negotiated_mtu == air_mtu {
                return;
            }
            st.negotiated_mtu = air_mtu;
        }
        self.send_line(&format!("mtu {air_mtu}"));
        let _ = self.wait_for(
            |s| s.starts_with("mtu ") || s.starts_with("error op=mtu"),
            Duration::from_millis(1500),
        );
    }

    pub fn ensure_authenticated(&self) -> bool {
        let Some(peer) = self.connected_peer() else {
            return false;
        };
        let authed = {
            let _guard = self.op_lock.lock().unwrap();
            let st = self.inbox.0.lock().unwrap();
            if st.connected_peer.is_none() {
                return false;
            }
            if st.authenticated {
                return true;
            }
            drop(st);
            self.authenticate_locked(&peer)
        };
        if authed {
            self.fire_session_ready(&peer);
        }
        authed
    }

    fn authenticate_locked(&self, peer_mac: &str) -> bool {
        let is_bonded = self.inbox.0.lock().unwrap().bonded_peers.contains(peer_mac);
        if is_bonded {
            self.send_line("encrypt");
            let ans = self.wait_for(
                |s| {
                    s.starts_with("encrypted ")
                        || s.starts_with("encryption failed")
                        || s.starts_with("error op=encrypt")
                },
                Duration::from_millis(2500),
            );
            if ans.as_deref().is_some_and(|s| s.starts_with("encrypted ")) {
                self.inbox.0.lock().unwrap().authenticated = true;
                return true;
            }
            self.inbox.0.lock().unwrap().bonded_peers.remove(peer_mac);
            let _ = self.wait_for(|s| s.starts_with("disconnected"), Duration::from_millis(400));
            let still_conn = self.inbox.0.lock().unwrap().connected_peer.is_some();
            if !still_conn {
                self.inbox.0.lock().unwrap().connecting = true;
                self.send_line(&format!("connect addr={peer_mac} addr_type=random"));
                let ok = self
                    .wait_for(|s| s.starts_with("connected "), Duration::from_millis(2500))
                    .is_some();
                let mtu = {
                    let mut st = self.inbox.0.lock().unwrap();
                    st.connecting = false;
                    if !ok {
                        return false;
                    }
                    st.connected_peer = Some(peer_mac.to_string());
                    if st.negotiated_mtu == 0 {
                        st.negotiated_mtu = 185;
                    }
                    st.negotiated_mtu
                };
                self.send_line(&format!("mtu {mtu}"));
                let _ = self.wait_for(|s| s.starts_with("mtu "), Duration::from_millis(1500));
            }
        }

        self.inbox.0.lock().unwrap().pending_pin = None;
        for pair_cmd in [
            "pair io=keyboard bond=1 sc=1 mitm=1",
            "pair io=none bond=1 sc=1 mitm=0",
        ] {
            self.send_line(pair_cmd);
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut retry_just_works = false;
            while Instant::now() < deadline {
                let rem = deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(100));
                let Some(ln) = self.wait_for(
                    |s| {
                        s.starts_with("paired ")
                            || s.starts_with("pairing ")
                            || s.starts_with("error op=pair")
                    },
                    rem,
                ) else {
                    return false;
                };
                if ln.starts_with("error") {
                    return false;
                }
                if ln.starts_with("pairing failed") {
                    if ln.contains("reason=0x03") && pair_cmd.contains("io=keyboard") {
                        retry_just_works = true;
                        break;
                    }
                    return false;
                }
                if ln.starts_with("paired ") {
                    let mut st = self.inbox.0.lock().unwrap();
                    st.authenticated = true;
                    st.bonded_peers.insert(peer_mac.to_string());
                    return true;
                }
                if ln.starts_with("pairing passkey enter") {
                    let pin = parse_kv(&ln)
                        .get("pin")
                        .cloned()
                        .or_else(|| self.inbox.0.lock().unwrap().pending_pin.clone());
                    let Some(p) = pin.and_then(|v| v.parse::<u32>().ok()) else {
                        return false;
                    };
                    self.send_line(&format!("passkey {p:06}"));
                } else if ln.starts_with("pairing compare") {
                    self.send_line("confirm yes");
                }
            }
            if !retry_just_works {
                break;
            }
        }
        false
    }

    pub fn cancel_pairing(&self) {
        self.send_line("pair-cancel");
    }

    pub fn pair_with_numeric_pin(&self, peer_mac: &str, pin: u32, timeout: Duration) -> bool {
        if !self.ensure_peer(peer_mac, false) {
            return false;
        }
        let authed = {
            let _guard = self.op_lock.lock().unwrap();
            {
                let mut st = self.inbox.0.lock().unwrap();
                if st.authenticated {
                    return true;
                }
                st.lines.retain(|r| {
                    !(r.starts_with("paired ")
                        || r.starts_with("pairing ")
                        || r.starts_with("error op=pair"))
                });
            }
            self.send_line(&format!(
                "pair io=yesno bond=1 sc=1 mitm=1 pin={:06}",
                pin % 1_000_000
            ));
            let deadline = Instant::now() + timeout;
            let mut sent_central_yes = false;
            let mut ok = false;
            while Instant::now() < deadline {
                let rem = deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(100));
                let Some(ln) = self.wait_for(
                    |s| {
                        s.starts_with("paired ")
                            || s.starts_with("pairing ")
                            || s.starts_with("error op=pair")
                            || s.starts_with("disconnected")
                    },
                    rem,
                ) else {
                    return false;
                };
                if ln.starts_with("error")
                    || ln.starts_with("disconnected")
                    || ln.starts_with("pairing failed")
                {
                    return false;
                }
                if ln.starts_with("pairing compare") && !sent_central_yes {
                    self.send_line("confirm yes");
                    sent_central_yes = true;
                } else if ln.starts_with("paired ") {
                    let mut st = self.inbox.0.lock().unwrap();
                    st.authenticated = true;
                    st.bonded_peers.insert(peer_mac.to_string());
                    ok = true;
                    break;
                }
            }
            ok
        };
        if authed {
            self.fire_session_ready(peer_mac);
        }
        authed
    }

    pub fn disconnect_peer(&self) {
        let _guard = self.op_lock.lock().unwrap();
        if self.inbox.0.lock().unwrap().connected_peer.is_some() {
            self.send_line("disconnect");
            let _ = self.wait_for(
                |s| s.starts_with("disconnected") || s.starts_with("error"),
                Duration::from_millis(1500),
            );
            let mut st = self.inbox.0.lock().unwrap();
            st.connected_peer = None;
            st.authenticated = false;
            st.negotiated_mtu = 0;
        }
    }

    pub fn write_cccd_raw(&self, handle: u16, cccd_bytes: &[u8]) -> bool {
        let _guard = self.op_lock.lock().unwrap();
        if self.inbox.0.lock().unwrap().connected_peer.is_none() || handle == 0 {
            return false;
        }
        self.send_line(&format!("write 0x{handle:04x} {}", hex_encode(cccd_bytes)));
        let ok_p = format!("written 0x{handle:04x}");
        let err_p = format!("error op=write handle=0x{handle:04x}");
        self.wait_for(
            |s| s.starts_with(&ok_p) || s.starts_with(&err_p),
            Duration::from_secs(2),
        )
        .is_some_and(|s| s.starts_with("written "))
    }

    pub fn att_read(&self, peer_mac: &str, handle: u16, need_auth: bool) -> Vec<u8> {
        if !self.ensure_peer(peer_mac, need_auth) {
            return Vec::new();
        }
        let mut authed_fire = false;
        let out = {
            let _guard = self.op_lock.lock().unwrap();
            let ok_p = format!("value 0x{handle:04x}");
            let err_p = format!("error op=read handle=0x{handle:04x}");
            let mut res = Vec::new();
            for attempt in 0..2 {
                self.send_line(&format!("read 0x{handle:04x}"));
                let ans = self.wait_for(
                    |s| s.starts_with(&ok_p) || s.starts_with(&err_p),
                    Duration::from_secs(3),
                );
                if let Some(a) = ans {
                    if a.starts_with("value ") {
                        if let Some(hex_part) = a.split_whitespace().nth(2) {
                            res = hex_decode(hex_part);
                        }
                        break;
                    }
                    if a.contains("code=0x05") && attempt == 0 && self.authenticate_locked(peer_mac)
                    {
                        authed_fire = true;
                        continue;
                    }
                }
                break;
            }
            res
        };
        if authed_fire {
            self.fire_session_ready(peer_mac);
        }
        out
    }

    pub fn att_write(
        &self,
        peer_mac: &str,
        handle: u16,
        data: &[u8],
        with_rsp: bool,
        need_auth: bool,
    ) -> bool {
        if !self.ensure_peer(peer_mac, need_auth) {
            return false;
        }
        let hex_data = hex_encode(data);
        let mut authed_fire = false;
        let ok = {
            let _guard = self.op_lock.lock().unwrap();
            if !with_rsp {
                self.send_line(&format!("write-cmd 0x{handle:04x} {hex_data}"));
                return true;
            }
            let ok_p = format!("written 0x{handle:04x}");
            let err_p = format!("error op=write handle=0x{handle:04x}");
            let mut written = false;
            for attempt in 0..2 {
                self.send_line(&format!("write 0x{handle:04x} {hex_data}"));
                let ans = self.wait_for(
                    |s| s.starts_with(&ok_p) || s.starts_with(&err_p),
                    Duration::from_secs(3),
                );
                if let Some(a) = ans {
                    if a.starts_with("written ") {
                        written = true;
                        break;
                    }
                    if a.contains("code=0x05") && attempt == 0 && self.authenticate_locked(peer_mac)
                    {
                        authed_fire = true;
                        continue;
                    }
                }
                break;
            }
            written
        };
        if authed_fire {
            self.fire_session_ready(peer_mac);
        }
        ok
    }
}

struct BridgePeerState {
    connected_devs: BTreeSet<String>,
    active_dev_path: String,
    cur_is_hid: bool,
    pin_override: Option<String>,
    woke_qemu_pids: HashSet<i32>,
    notifying: HashMap<String, (u16, u8)>, // cpath -> (cccd, props)
    adv_registered: bool,
    bcn_registered: bool,
    device_dir: PathBuf,
}

impl BridgePeerState {
    fn update_badge(&self, client: &BleSockClient) {
        if let Some(pin) = &self.pin_override {
            write_ble_status(&self.device_dir, &format!("PIN {pin}"));
        } else if !self.connected_devs.is_empty() || client.connected_peer().is_some() {
            write_ble_status(&self.device_dir, "BLE ON");
        } else if self.adv_registered || self.bcn_registered {
            write_ble_status(&self.device_dir, "BLE");
        } else {
            write_ble_status(&self.device_dir, "OFF");
        }
    }

    fn wake_guest_for_ble(&mut self) {
        let ppid = unsafe { libc::getppid() };
        if ppid <= 1 {
            return;
        }
        let Ok(entries) = fs::read_dir("/proc") else {
            return;
        };
        let my_pid = unsafe { libc::getpid() };
        for ent in entries.flatten() {
            let Ok(pid) = ent.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            if pid == my_pid {
                continue;
            }
            let Ok(st) = fs::read_to_string(ent.path().join("stat")) else {
                continue;
            };
            let Some(rp) = st.rfind(')') else { continue };
            let fields: Vec<&str> = st[rp + 1..].split_whitespace().collect();
            if fields.len() >= 2 && fields[0] == "T" && fields[1].parse::<i32>().ok() == Some(ppid)
            {
                let cmd = fs::read(ent.path().join("cmdline")).unwrap_or_default();
                if String::from_utf8_lossy(&cmd).contains("qemu-system-arm") {
                    unsafe {
                        let _ = libc::kill(pid, libc::SIGCONT);
                    }
                    self.woke_qemu_pids.insert(pid);
                }
            }
        }
    }

    fn restore_guest_sleep(&mut self) {
        if self.woke_qemu_pids.is_empty() {
            return;
        }
        let ppid = unsafe { libc::getppid() };
        let panel_stopped = fs::read_to_string(format!("/proc/{ppid}/status"))
            .ok()
            .is_some_and(|txt| {
                txt.lines()
                    .any(|l| l.starts_with("State:") && (l.contains("\tT") || l.contains(" T ")))
            });
        for pid in self.woke_qemu_pids.drain() {
            if panel_stopped {
                unsafe {
                    let _ = libc::kill(pid, libc::SIGSTOP);
                }
            }
        }
    }
}

fn extract_opts_dev_and_mtu(opts: &HashMap<String, OwnedValue>) -> (Option<String>, u16, Option<String>) {
    let dev = opts.get("device").and_then(|v| {
        v.downcast_ref::<ObjectPath>()
            .map(|p| p.to_string())
            .ok()
            .or_else(|| v.downcast_ref::<&str>().ok().map(str::to_string))
    });
    let mtu = opts
        .get("mtu")
        .and_then(|v| v.downcast_ref::<u16>().ok())
        .unwrap_or(0);
    let wtype = opts
        .get("type")
        .and_then(|v| v.downcast_ref::<&str>().ok().map(str::to_string));
    (dev, mtu, wtype)
}

struct GattServiceObj {
    uuid: String,
    primary: bool,
}

#[interface(name = "org.bluez.GattService1")]
impl GattServiceObj {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> &str {
        &self.uuid
    }

    #[zbus(property, name = "Primary")]
    fn primary(&self) -> bool {
        self.primary
    }
}

struct GattCharObj {
    cpath: String,
    service_path: OwnedObjectPath,
    ch: GattChar,
    flags: Vec<String>,
    value: Arc<Mutex<Vec<u8>>>,
    notifying: Arc<AtomicBool>,
    client: Arc<BleSockClient>,
    peer_state: Arc<Mutex<BridgePeerState>>,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl GattCharObj {
    fn read_value(&self, options: HashMap<String, OwnedValue>) -> zbus::fdo::Result<Vec<u8>> {
        if let Some(sv) = &self.ch.static_value {
            return Ok(sv.clone());
        }
        let (opt_dev, air_mtu, _) = extract_opts_dev_and_mtu(&options);
        let peer = {
            let mut ps = self.peer_state.lock().unwrap();
            ps.wake_guest_for_ble();
            if let Some(d) = &opt_dev {
                ps.connected_devs.insert(d.clone());
            }
            let fb = self.client.connected_peer();
            let (mac, act) =
                resolve_peer_mac(opt_dev.as_deref(), &ps.active_dev_path, &ps.connected_devs, fb.as_deref());
            ps.active_dev_path = act;
            mac
        };
        let need_auth = self.ch.perms != 0 || self.ch.hid_encrypt;
        if self.client.ensure_peer(&peer, need_auth) && air_mtu >= 23 {
            self.client.sync_mtu(air_mtu);
        }
        let data = self.client.att_read(&peer, self.ch.value_handle, need_auth);
        *self.value.lock().unwrap() = data.clone();
        self.peer_state.lock().unwrap().update_badge(&self.client);
        Ok(data)
    }

    fn write_value(
        &self,
        value: Vec<u8>,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        if self.ch.static_value.is_some() {
            return Ok(());
        }
        let (opt_dev, air_mtu, wtype) = extract_opts_dev_and_mtu(&options);
        let peer = {
            let mut ps = self.peer_state.lock().unwrap();
            ps.wake_guest_for_ble();
            if let Some(d) = &opt_dev {
                ps.connected_devs.insert(d.clone());
            }
            let fb = self.client.connected_peer();
            let (mac, act) =
                resolve_peer_mac(opt_dev.as_deref(), &ps.active_dev_path, &ps.connected_devs, fb.as_deref());
            ps.active_dev_path = act;
            mac
        };
        let need_auth = self.ch.perms != 0;
        let with_rsp = wtype.as_deref() != Some("command") && (self.ch.props & 0x08) != 0;
        if self.client.ensure_peer(&peer, need_auth) && air_mtu >= 23 {
            self.client.sync_mtu(air_mtu);
        }
        self.client
            .att_write(&peer, self.ch.value_handle, &value, with_rsp, need_auth);
        self.peer_state.lock().unwrap().update_badge(&self.client);
        Ok(())
    }

    async fn start_notify(
        &self,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.notifying.store(true, Ordering::Relaxed);
        let peer = {
            let mut ps = self.peer_state.lock().unwrap();
            ps.wake_guest_for_ble();
            ps.notifying
                .insert(self.cpath.clone(), (self.ch.cccd, self.ch.props));
            let fb = self.client.connected_peer();
            let (mac, act) =
                resolve_peer_mac(None, &ps.active_dev_path, &ps.connected_devs, fb.as_deref());
            ps.active_dev_path = act;
            mac
        };
        let _ = self.notifying_changed(&emitter).await;
        if self.ch.cccd != 0 {
            let cccd_bytes = if (self.ch.props & 0x20) != 0 {
                [0x02u8, 0x00]
            } else {
                [0x01u8, 0x00]
            };
            let need_auth = self.ch.perms != 0 || self.ch.hid_encrypt;
            let client = Arc::clone(&self.client);
            let cccd = self.ch.cccd;
            std::thread::spawn(move || {
                client.att_write(&peer, cccd, &cccd_bytes, true, need_auth);
            });
        }
        Ok(())
    }

    async fn stop_notify(
        &self,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.notifying.store(false, Ordering::Relaxed);
        {
            let mut ps = self.peer_state.lock().unwrap();
            ps.notifying.remove(&self.cpath);
        }
        let _ = self.notifying_changed(&emitter).await;
        if self.ch.cccd != 0 {
            if let Some(peer) = self.client.connected_peer() {
                let client = Arc::clone(&self.client);
                let cccd = self.ch.cccd;
                std::thread::spawn(move || {
                    client.att_write(&peer, cccd, &[0x00, 0x00], true, false);
                });
            }
        }
        Ok(())
    }

    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> &str {
        &self.ch.uuid
    }

    #[zbus(property, name = "Service")]
    fn service(&self) -> OwnedObjectPath {
        self.service_path.clone()
    }

    #[zbus(property, name = "Flags")]
    fn flags(&self) -> Vec<String> {
        self.flags.clone()
    }

    #[zbus(property, name = "Value")]
    fn value(&self) -> Vec<u8> {
        if let Some(sv) = &self.ch.static_value {
            sv.clone()
        } else {
            self.value.lock().unwrap().clone()
        }
    }

    #[zbus(property, name = "Notifying")]
    fn notifying(&self) -> bool {
        self.notifying.load(Ordering::Relaxed)
    }
}

struct GattDescObj {
    char_path: OwnedObjectPath,
    dsc: GattDesc,
    flags: Vec<String>,
    client: Arc<BleSockClient>,
    peer_state: Arc<Mutex<BridgePeerState>>,
}

#[interface(name = "org.bluez.GattDescriptor1")]
impl GattDescObj {
    fn read_value(&self, options: HashMap<String, OwnedValue>) -> zbus::fdo::Result<Vec<u8>> {
        let (opt_dev, _, _) = extract_opts_dev_and_mtu(&options);
        let peer = {
            let mut ps = self.peer_state.lock().unwrap();
            let fb = self.client.connected_peer();
            let (mac, act) =
                resolve_peer_mac(opt_dev.as_deref(), &ps.active_dev_path, &ps.connected_devs, fb.as_deref());
            ps.active_dev_path = act;
            mac
        };
        Ok(self.client.att_read(&peer, self.dsc.handle, self.dsc.perms != 0))
    }

    fn write_value(
        &self,
        value: Vec<u8>,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let (opt_dev, _, _) = extract_opts_dev_and_mtu(&options);
        let peer = {
            let mut ps = self.peer_state.lock().unwrap();
            let fb = self.client.connected_peer();
            let (mac, act) =
                resolve_peer_mac(opt_dev.as_deref(), &ps.active_dev_path, &ps.connected_devs, fb.as_deref());
            ps.active_dev_path = act;
            mac
        };
        self.client
            .att_write(&peer, self.dsc.handle, &value, true, self.dsc.perms != 0);
        Ok(())
    }

    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> &str {
        &self.dsc.uuid
    }

    #[zbus(property, name = "Characteristic")]
    fn characteristic(&self) -> OwnedObjectPath {
        self.char_path.clone()
    }

    #[zbus(property, name = "Flags")]
    fn flags(&self) -> Vec<String> {
        self.flags.clone()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct AdvConfig {
    adv_type: String,
    name: String,
    uuids: Vec<String>,
    appearance: u16,
    mfg: HashMap<u16, Vec<u8>>,
    service_data: HashMap<String, Vec<u8>>,
}

struct PeripheralAdvObj {
    cfg: AdvConfig,
}

#[interface(name = "org.bluez.LEAdvertisement1")]
impl PeripheralAdvObj {
    fn release(&self) {}

    #[zbus(property, name = "Type")]
    fn adv_type(&self) -> &str {
        &self.cfg.adv_type
    }

    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<String> {
        self.cfg.uuids.clone()
    }

    #[zbus(property, name = "LocalName")]
    fn local_name(&self) -> &str {
        &self.cfg.name
    }

    #[zbus(property, name = "Appearance")]
    fn appearance(&self) -> u16 {
        self.cfg.appearance
    }

    #[zbus(property, name = "Discoverable")]
    fn discoverable(&self) -> bool {
        true
    }

    #[zbus(property, name = "MinInterval")]
    fn min_interval(&self) -> u32 {
        80
    }

    #[zbus(property, name = "MaxInterval")]
    fn max_interval(&self) -> u32 {
        100
    }

    #[zbus(property, name = "ManufacturerData")]
    fn manufacturer_data(&self) -> HashMap<u16, OwnedValue> {
        self.cfg
            .mfg
            .iter()
            .filter_map(|(&k, v)| OwnedValue::try_from(Value::from(v.clone())).ok().map(|ov| (k, ov)))
            .collect()
    }

    #[zbus(property, name = "ServiceData")]
    fn service_data(&self) -> HashMap<String, OwnedValue> {
        self.cfg
            .service_data
            .iter()
            .filter_map(|(k, v)| {
                OwnedValue::try_from(Value::from(v.clone()))
                    .ok()
                    .map(|ov| (k.clone(), ov))
            })
            .collect()
    }
}

struct BroadcastAdvObj {
    cfg: AdvConfig,
}

#[interface(name = "org.bluez.LEAdvertisement1")]
impl BroadcastAdvObj {
    fn release(&self) {}

    #[zbus(property, name = "Type")]
    fn adv_type(&self) -> &str {
        "broadcast"
    }

    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<String> {
        self.cfg.uuids.clone()
    }

    #[zbus(property, name = "ManufacturerData")]
    fn manufacturer_data(&self) -> HashMap<u16, OwnedValue> {
        self.cfg
            .mfg
            .iter()
            .filter_map(|(&k, v)| OwnedValue::try_from(Value::from(v.clone())).ok().map(|ov| (k, ov)))
            .collect()
    }

    #[zbus(property, name = "ServiceData")]
    fn service_data(&self) -> HashMap<String, OwnedValue> {
        self.cfg
            .service_data
            .iter()
            .filter_map(|(k, v)| {
                OwnedValue::try_from(Value::from(v.clone()))
                    .ok()
                    .map(|ov| (k.clone(), ov))
            })
            .collect()
    }
}

struct AgentObj {
    conn: Connection,
    client: Arc<BleSockClient>,
    peer_state: Arc<Mutex<BridgePeerState>>,
}

#[interface(name = "org.bluez.Agent1")]
impl AgentObj {
    fn release(&self) {}

    fn request_pin_code(&self, _device: ObjectPath<'_>) -> zbus::fdo::Result<String> {
        Ok("000000".to_string())
    }

    async fn display_pin_code(&self, device: ObjectPath<'_>, pincode: String) {
        let dev_str = device.to_string();
        trust_device(&self.conn, &dev_str).await;
        let mut ps = self.peer_state.lock().unwrap();
        ps.pin_override = Some(pincode);
        ps.update_badge(&self.client);
    }

    fn request_passkey(&self, _device: ObjectPath<'_>) -> zbus::fdo::Result<u32> {
        Ok(0)
    }

    async fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, _entered: u16) {
        let dev_str = device.to_string();
        trust_device(&self.conn, &dev_str).await;
        let is_hid = {
            let mut ps = self.peer_state.lock().unwrap();
            ps.wake_guest_for_ble();
            ps.pin_override = Some(format!("{passkey:06}"));
            ps.update_badge(&self.client);
            ps.cur_is_hid
        };
        if !is_hid && !dev_str.is_empty() {
            let mac = mac_from_dev_path(&dev_str);
            let client = Arc::clone(&self.client);
            let ps = Arc::clone(&self.peer_state);
            thread::spawn(move || {
                client.pair_with_numeric_pin(&mac, passkey, Duration::from_secs(28));
                let mut g = ps.lock().unwrap();
                g.pin_override = None;
                g.update_badge(&client);
            });
        }
    }

    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
    ) -> Result<(), zbus::fdo::Error> {
        let dev_str = device.to_string();
        let is_hid = {
            let mut ps = self.peer_state.lock().unwrap();
            ps.wake_guest_for_ble();
            ps.pin_override = Some(format!("{passkey:06}"));
            if !dev_str.is_empty() {
                ps.connected_devs.insert(dev_str.clone());
                ps.active_dev_path = dev_str.clone();
            }
            ps.update_badge(&self.client);
            ps.cur_is_hid
        };
        if is_hid || dev_str.is_empty() {
            if !dev_str.is_empty() {
                trust_device(&self.conn, &dev_str).await;
            }
            return Ok(());
        }
        let mac = mac_from_dev_path(&dev_str);
        let client = Arc::clone(&self.client);
        let (tx, rx) = futures_channel_oneshot();
        thread::spawn(move || {
            let ok = client.pair_with_numeric_pin(&mac, passkey, Duration::from_secs(28));
            tx.send(ok);
        });
        let ok = rx.recv().await;
        {
            let mut ps = self.peer_state.lock().unwrap();
            ps.pin_override = None;
            ps.update_badge(&self.client);
        }
        if ok {
            trust_device(&self.conn, &dev_str).await;
            Ok(())
        } else {
            Err(zbus::fdo::Error::Failed(
                "Pairing rejected on Flipper".to_string(),
            ))
        }
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> zbus::fdo::Result<()> {
        trust_device(&self.conn, device.as_str()).await;
        Ok(())
    }

    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        _uuid: String,
    ) -> zbus::fdo::Result<()> {
        trust_device(&self.conn, device.as_str()).await;
        Ok(())
    }

    fn cancel(&self) {
        let mut ps = self.peer_state.lock().unwrap();
        ps.pin_override = None;
        ps.update_badge(&self.client);
        self.client.cancel_pairing();
    }
}

mod waker_box {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    #[derive(Default)]
    pub struct Inner {
        pub val: Option<bool>,
        pub waker: Option<Waker>,
    }

    pub struct Tx(pub Arc<Mutex<Inner>>);
    pub struct Rx(pub Arc<Mutex<Inner>>);

    impl Tx {
        pub fn send(self, v: bool) {
            let mut g = self.0.lock().unwrap();
            g.val = Some(v);
            if let Some(w) = g.waker.take() {
                w.wake();
            }
        }
    }

    impl Rx {
        pub async fn recv(self) -> bool {
            struct Fut(Arc<Mutex<Inner>>);
            impl Future for Fut {
                type Output = bool;
                fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<bool> {
                    let mut g = self.0.lock().unwrap();
                    if let Some(v) = g.val {
                        Poll::Ready(v)
                    } else {
                        g.waker = Some(cx.waker().clone());
                        Poll::Pending
                    }
                }
            }
            Fut(self.0).await
        }
    }
}
fn futures_channel_oneshot() -> (waker_box::Tx, waker_box::Rx) {
    let inner = Arc::new(Mutex::new(waker_box::Inner::default()));
    (waker_box::Tx(Arc::clone(&inner)), waker_box::Rx(inner))
}

async fn trust_device(conn: &Connection, dev_path: &str) {
    if dev_path.is_empty() {
        return;
    }
    let _ = conn
        .call_method(
            Some("org.bluez"),
            dev_path,
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.bluez.Device1", "Trusted", Value::from(true)),
        )
        .await;
}

async fn device_is_paired(conn: &Connection, dev_path: &str) -> bool {
    if dev_path.is_empty() {
        return false;
    }
    let Ok(reply) = conn
        .call_method(
            Some("org.bluez"),
            dev_path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.bluez.Device1", "Paired"),
        )
        .await
    else {
        return false;
    };
    reply
        .body()
        .deserialize::<OwnedValue>()
        .ok()
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(false)
}

async fn set_adapter_prop(conn: &Connection, prop: &str, val: Value<'_>) {
    let _ = conn
        .call_method(
            Some("org.bluez"),
            ADAPTER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.bluez.Adapter1", prop, val),
        )
        .await;
}

static STOP_BLE: AtomicBool = AtomicBool::new(false);
extern "C" fn on_ble_sig(_: libc::c_int) {
    STOP_BLE.store(true, Ordering::Relaxed);
}

pub fn run_ble_daemon(device_dir: &Path) -> i32 {
    unsafe {
        let _ = libc::setsid();
        libc::signal(libc::SIGTERM, on_ble_sig as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_ble_sig as *const () as libc::sighandler_t);
    }

    zbus::block_on(async move { run_ble_async(device_dir).await })
}

async fn run_ble_async(device_dir: &Path) -> i32 {
    let Ok(conn) = Connection::system().await else {
        eprintln!("cz-unleashed: system D-Bus unavailable; BLE disabled");
        return 0;
    };

    let (async_tx, async_rx) = mpsc::channel::<String>();
    let Some(client) = BleSockClient::connect(&device_dir.join("ble.sock"), async_tx.clone(), &STOP_BLE) else {
        return 0;
    };

    let peer_state = Arc::new(Mutex::new(BridgePeerState {
        connected_devs: BTreeSet::new(),
        active_dev_path: String::new(),
        cur_is_hid: false,
        pin_override: None,
        woke_qemu_pids: HashSet::new(),
        notifying: HashMap::new(),
        adv_registered: false,
        bcn_registered: false,
        device_dir: device_dir.to_path_buf(),
    }));

    {
        let ps_replay = Arc::clone(&peer_state);
        let cl_replay = Arc::clone(&client);
        client.set_on_session_ready(move |_peer_mac| {
            let items: Vec<(u16, u8)> = ps_replay
                .lock()
                .unwrap()
                .notifying
                .values()
                .copied()
                .collect();
            for (cccd, props) in items {
                if cccd != 0 {
                    let bytes = if (props & 0x20) != 0 {
                        [0x02u8, 0x00]
                    } else {
                        [0x01u8, 0x00]
                    };
                    cl_replay.write_cccd_raw(cccd, &bytes);
                }
            }
        });
    }

    // Subscribe to BlueZ Device1 PropertiesChanged signals on a background task
    if let Ok(rule) = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender("org.bluez")
        .and_then(|b| b.interface("org.freedesktop.DBus.Properties"))
        .and_then(|b| b.member("PropertiesChanged"))
        .map(|b| b.build())
    {
        if let Ok(mut stream) = MessageStream::for_match_rule(rule, &conn, Some(64)).await {
            let tx_sig = async_tx.clone();
            let conn_sig = conn.clone();
            let ps_sig = Arc::clone(&peer_state);
            let cl_sig = Arc::clone(&client);
            conn.executor().spawn(async move {
                while let Some(Ok(msg)) = stream.next().await {
                    let Some(path) = msg.header().path().map(|p| p.to_string()) else {
                        continue;
                    };
                    let Ok((iface, changed, _inv)) = msg
                        .body()
                        .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                    else {
                        continue;
                    };
                    if iface != "org.bluez.Device1" {
                        continue;
                    }
                    let paired = changed
                        .get("Paired")
                        .and_then(|v| bool::try_from(v).ok())
                        .unwrap_or(false);
                    let bonded = changed
                        .get("Bonded")
                        .and_then(|v| bool::try_from(v).ok())
                        .unwrap_or(false);
                    if paired || bonded {
                        trust_device(&conn_sig, &path).await;
                    }
                    if let Some(conn_val) = changed
                        .get("Connected")
                        .and_then(|v| bool::try_from(v).ok())
                    {
                        if conn_val {
                            trust_device(&conn_sig, &path).await;
                            let is_hid = {
                                let mut ps = ps_sig.lock().unwrap();
                                ps.connected_devs.insert(path.clone());
                                ps.active_dev_path = path.clone();
                                ps.wake_guest_for_ble();
                                ps.update_badge(&cl_sig);
                                ps.cur_is_hid
                            };
                            let already_paired = device_is_paired(&conn_sig, &path).await;
                            let mac = mac_from_dev_path(&path);
                            let cl = Arc::clone(&cl_sig);
                            let ps2 = Arc::clone(&ps_sig);
                            thread::spawn(move || {
                                cl.ensure_peer(&mac, is_hid || already_paired);
                                ps2.lock().unwrap().update_badge(&cl);
                            });
                            let _ = tx_sig.send("__bump_idle".to_string());
                        } else {
                            let empty = {
                                let mut ps = ps_sig.lock().unwrap();
                                ps.connected_devs.remove(&path);
                                if ps.active_dev_path == path {
                                    ps.active_dev_path =
                                        ps.connected_devs.iter().next().cloned().unwrap_or_default();
                                }
                                ps.connected_devs.is_empty()
                            };
                            if empty {
                                let cl = Arc::clone(&cl_sig);
                                let ps2 = Arc::clone(&ps_sig);
                                let tx2 = tx_sig.clone();
                                thread::spawn(move || {
                                    cl.disconnect_peer();
                                    let mut g = ps2.lock().unwrap();
                                    g.pin_override = None;
                                    g.restore_guest_sleep();
                                    g.update_badge(&cl);
                                    let _ = tx2.send("__schedule_idle".to_string());
                                });
                            }
                        }
                    }
                }
            }, "bluez-signals").detach();
        }
    }

    let mut radio = RadioClaim::new();
    let mut app_registered = false;
    let mut adv_registered = false;
    let mut bcn_registered = false;
    let mut agent_registered = false;
    let mut agent_cap = String::new();
    let mut qemu_wants_adv = false;
    let mut qemu_wants_bcn = false;
    let mut cur_gatt_services: Vec<GattService> = Vec::new();
    let mut cur_adv_cfg: Option<AdvConfig> = None;
    let mut cur_bcn_cfg: Option<AdvConfig> = None;
    let mut exported_paths: Vec<(String, &'static str)> = Vec::new();
    type CharSlot = (String, Arc<Mutex<Vec<u8>>>);
    let mut char_by_vh: HashMap<u16, CharSlot> = HashMap::new();
    let mut last_bcn_ts: Option<Instant> = None;
    let idle_seq = Arc::new(AtomicU64::new(0));

    let _ = conn.object_server().at(APP_ROOT, ObjectManager).await;

    let schedule_idle = |seq_arc: &Arc<AtomicU64>, tx: &mpsc::Sender<String>, secs: u64| {
        let s = seq_arc.fetch_add(1, Ordering::SeqCst) + 1;
        let tx_c = tx.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(secs));
            let _ = tx_c.send(format!("__idle_check {s}"));
        });
    };

    while !STOP_BLE.load(Ordering::Relaxed) {
        let line = match async_rx.recv_timeout(Duration::from_millis(400)) {
            Ok(l) => l,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if line == "eof" {
            break;
        }
        if line == "__bump_idle" {
            idle_seq.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        if line == "__schedule_idle" {
            schedule_idle(&idle_seq, &async_tx, RADIO_IDLE_RELEASE_SEC);
            continue;
        }
        if let Some(seq_str) = line.strip_prefix("__idle_check ") {
            let Ok(seq) = seq_str.parse::<u64>() else {
                continue;
            };
            let has_conn = !peer_state.lock().unwrap().connected_devs.is_empty()
                || client.is_busy_or_connected();
            if qemu_wants_adv || qemu_wants_bcn || has_conn {
                continue;
            }
            if seq == idle_seq.load(Ordering::SeqCst) {
                // Full idle elapsed with BLE off & 0 peers -> clean teardown and exit daemon (0 MB idle)!
                break;
            }
            continue;
        }

        if line.starts_with("security-request") {
            let (is_hid, act_path) = {
                let mut ps = peer_state.lock().unwrap();
                ps.wake_guest_for_ble();
                (ps.cur_is_hid, ps.active_dev_path.clone())
            };
            if is_hid || device_is_paired(&conn, &act_path).await {
                let cl = Arc::clone(&client);
                let ps2 = Arc::clone(&peer_state);
                thread::spawn(move || {
                    cl.ensure_authenticated();
                    ps2.lock().unwrap().update_badge(&cl);
                });
            }
            continue;
        }

        if line.starts_with("notify ") || line.starts_with("indicate ") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 {
                if let Ok(vh) = u16::from_str_radix(parts[1].trim_start_matches("0x"), 16) {
                    let data = if parts.len() >= 3 {
                        hex_decode(parts[2])
                    } else {
                        Vec::new()
                    };
                    if let Some((cpath, val_arc)) = char_by_vh.get(&vh) {
                        *val_arc.lock().unwrap() = data;
                        if let Ok(iface_ref) = conn
                            .object_server()
                            .interface::<_, GattCharObj>(cpath.as_str())
                            .await
                        {
                            let g = iface_ref.get().await;
                            if g.notifying.load(Ordering::Relaxed) {
                                let _ = g.value_changed(iface_ref.signal_emitter()).await;
                            }
                        }
                    }
                }
            }
            continue;
        }

        if line.starts_with("disconnected") {
            peer_state.lock().unwrap().update_badge(&client);
            schedule_idle(&idle_seq, &async_tx, RADIO_IDLE_RELEASE_SEC);
            continue;
        }

        if line.starts_with("adv ") {
            if line == "adv off" {
                qemu_wants_adv = false;
                let has_conn = !peer_state.lock().unwrap().connected_devs.is_empty()
                    || client.is_busy_or_connected();
                if has_conn {
                    peer_state.lock().unwrap().update_badge(&client);
                    continue;
                }
                schedule_idle(&idle_seq, &async_tx, RADIO_IDLE_RELEASE_SEC);
                continue;
            }

            qemu_wants_adv = true;
            idle_seq.fetch_add(1, Ordering::SeqCst);

            if bcn_registered {
                let _ = conn
                    .call_method(
                        Some("org.bluez"),
                        ADAPTER_PATH,
                        Some("org.bluez.LEAdvertisingManager1"),
                        "UnregisterAdvertisement",
                        &(ObjectPath::from_static_str_unchecked(BCN_PATH),),
                    )
                    .await;
                let _ = conn.object_server().remove::<BroadcastAdvObj, _>(BCN_PATH).await;
                bcn_registered = false;
                cur_bcn_cfg = None;
                peer_state.lock().unwrap().bcn_registered = false;
            }

            let kv = parse_kv(&line);
            let ad = parse_ad_structures(kv.get("data").map(String::as_str).unwrap_or(""));
            let scan = parse_ad_structures(kv.get("scan").map(String::as_str).unwrap_or(""));
            let local_name = ad
                .name
                .or(scan.name)
                .unwrap_or_else(|| "Flipper Kali".to_string());
            let mut uuids = ad.uuids;
            for u in scan.uuids {
                if !uuids.contains(&u) {
                    uuids.push(u);
                }
            }
            let mut mfg = scan.mfg;
            mfg.extend(ad.mfg);
            let mut svc_data = scan.service_data;
            svc_data.extend(ad.service_data);
            let is_hid_adv = uuids.iter().any(|u| u.starts_with("00001812-"));
            let appearance = ad
                .appearance
                .or(scan.appearance)
                .unwrap_or(if is_hid_adv { 0x03C0 } else { 0x0000 });
            let adv_type = if kv.get("connectable").map(String::as_str).unwrap_or("1") == "1" {
                "peripheral".to_string()
            } else {
                "broadcast".to_string()
            };

            let new_adv = AdvConfig {
                adv_type,
                name: local_name.clone(),
                uuids,
                appearance,
                mfg,
                service_data: svc_data,
            };

            let cl_fetch = Arc::clone(&client);
            let services = enrich_gatt_services(cl_fetch.fetch_gatt());
            let is_hid = is_hid_adv || services.iter().any(|s| s.short_uuid == "1812");
            peer_state.lock().unwrap().cur_is_hid = is_hid;

            if !radio.acquire() {
                continue;
            }

            let want_cap = if is_hid {
                "NoInputNoOutput"
            } else {
                "DisplayYesNo"
            };
            if !agent_registered || agent_cap != want_cap {
                if agent_registered {
                    let _ = conn
                        .call_method(
                            Some("org.bluez"),
                            "/org/bluez",
                            Some("org.bluez.AgentManager1"),
                            "UnregisterAgent",
                            &(ObjectPath::from_static_str_unchecked(AGENT_PATH),),
                        )
                        .await;
                    let _ = conn.object_server().remove::<AgentObj, _>(AGENT_PATH).await;
                    agent_registered = false;
                }
                let _ = conn
                    .object_server()
                    .at(
                        AGENT_PATH,
                        AgentObj {
                            conn: conn.clone(),
                            client: Arc::clone(&client),
                            peer_state: Arc::clone(&peer_state),
                        },
                    )
                    .await;
                if conn
                    .call_method(
                        Some("org.bluez"),
                        "/org/bluez",
                        Some("org.bluez.AgentManager1"),
                        "RegisterAgent",
                        &(ObjectPath::from_static_str_unchecked(AGENT_PATH), want_cap),
                    )
                    .await
                    .is_ok()
                {
                    let _ = conn
                        .call_method(
                            Some("org.bluez"),
                            "/org/bluez",
                            Some("org.bluez.AgentManager1"),
                            "RequestDefaultAgent",
                            &(ObjectPath::from_static_str_unchecked(AGENT_PATH),),
                        )
                        .await;
                    agent_registered = true;
                    agent_cap = want_cap.to_string();
                }
            }

            set_adapter_prop(&conn, "Alias", Value::from(local_name.as_str())).await;
            set_adapter_prop(&conn, "PairableTimeout", Value::from(0u32)).await;
            set_adapter_prop(&conn, "Pairable", Value::from(true)).await;
            set_adapter_prop(&conn, "DiscoverableTimeout", Value::from(0u32)).await;
            set_adapter_prop(&conn, "Discoverable", Value::from(true)).await;

            if !app_registered || services != cur_gatt_services {
                if adv_registered {
                    let _ = conn
                        .call_method(
                            Some("org.bluez"),
                            ADAPTER_PATH,
                            Some("org.bluez.LEAdvertisingManager1"),
                            "UnregisterAdvertisement",
                            &(ObjectPath::from_static_str_unchecked(ADV_PATH),),
                        )
                        .await;
                    let _ = conn
                        .object_server()
                        .remove::<PeripheralAdvObj, _>(ADV_PATH)
                        .await;
                    adv_registered = false;
                    cur_adv_cfg = None;
                }
                if app_registered {
                    let _ = conn
                        .call_method(
                            Some("org.bluez"),
                            ADAPTER_PATH,
                            Some("org.bluez.GattManager1"),
                            "UnregisterApplication",
                            &(ObjectPath::from_static_str_unchecked(APP_ROOT),),
                        )
                        .await;
                    app_registered = false;
                }
                for (p, kind) in exported_paths.drain(..).rev() {
                    match kind {
                        "dsc" => {
                            let _ = conn.object_server().remove::<GattDescObj, _>(p.as_str()).await;
                        }
                        "chr" => {
                            let _ = conn.object_server().remove::<GattCharObj, _>(p.as_str()).await;
                        }
                        "svc" => {
                            let _ = conn
                                .object_server()
                                .remove::<GattServiceObj, _>(p.as_str())
                                .await;
                        }
                        _ => {}
                    }
                }
                char_by_vh.clear();
                peer_state.lock().unwrap().notifying.clear();

                for svc in &services {
                    if svc.short_uuid == "1800" || svc.short_uuid == "1801" {
                        continue;
                    }
                    let spath = format!("{APP_ROOT}/svc{:04x}", svc.handle);
                    let Ok(spath_obj) = OwnedObjectPath::try_from(spath.clone()) else {
                        continue;
                    };
                    let _ = conn
                        .object_server()
                        .at(
                            spath.as_str(),
                            GattServiceObj {
                                uuid: svc.uuid.clone(),
                                primary: svc.primary,
                            },
                        )
                        .await;
                    exported_paths.push((spath.clone(), "svc"));

                    for ch in &svc.chars {
                        let cpath = format!("{spath}/chr{:04x}", ch.value_handle);
                        let Ok(cpath_obj) = OwnedObjectPath::try_from(cpath.clone()) else {
                            continue;
                        };
                        let val_arc = Arc::new(Mutex::new(
                            ch.static_value.clone().unwrap_or_default(),
                        ));
                        if ch.static_value.is_none() {
                            char_by_vh
                                .insert(ch.value_handle, (cpath.clone(), Arc::clone(&val_arc)));
                        }
                        let flags = char_flags(ch.props, ch.perms, ch.hid_encrypt);
                        let _ = conn
                            .object_server()
                            .at(
                                cpath.as_str(),
                                GattCharObj {
                                    cpath: cpath.clone(),
                                    service_path: spath_obj.clone(),
                                    ch: ch.clone(),
                                    flags,
                                    value: val_arc,
                                    notifying: Arc::new(AtomicBool::new(false)),
                                    client: Arc::clone(&client),
                                    peer_state: Arc::clone(&peer_state),
                                },
                            )
                            .await;
                        exported_paths.push((cpath.clone(), "chr"));

                        for dsc in &ch.descs {
                            let dpath = format!("{cpath}/dsc{:04x}", dsc.handle);
                            let dflags = desc_flags(dsc.access, dsc.perms);
                            let _ = conn
                                .object_server()
                                .at(
                                    dpath.as_str(),
                                    GattDescObj {
                                        char_path: cpath_obj.clone(),
                                        dsc: dsc.clone(),
                                        flags: dflags,
                                        client: Arc::clone(&client),
                                        peer_state: Arc::clone(&peer_state),
                                    },
                                )
                                .await;
                            exported_paths.push((dpath, "dsc"));
                        }
                    }
                }

                cur_gatt_services = services;
                if !exported_paths.is_empty() {
                    let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
                    if let Err(e) = conn
                        .call_method(
                            Some("org.bluez"),
                            ADAPTER_PATH,
                            Some("org.bluez.GattManager1"),
                            "RegisterApplication",
                            &(ObjectPath::from_static_str_unchecked(APP_ROOT), empty_opts),
                        )
                        .await
                    {
                        eprintln!("cz-unleashed: BlueZ RegisterApplication: {e}");
                    } else {
                        app_registered = true;
                    }
                }
            }

            if !adv_registered || cur_adv_cfg.as_ref() != Some(&new_adv) {
                if adv_registered {
                    let _ = conn
                        .call_method(
                            Some("org.bluez"),
                            ADAPTER_PATH,
                            Some("org.bluez.LEAdvertisingManager1"),
                            "UnregisterAdvertisement",
                            &(ObjectPath::from_static_str_unchecked(ADV_PATH),),
                        )
                        .await;
                    let _ = conn
                        .object_server()
                        .remove::<PeripheralAdvObj, _>(ADV_PATH)
                        .await;
                    adv_registered = false;
                }
                let _ = conn
                    .object_server()
                    .at(
                        ADV_PATH,
                        PeripheralAdvObj {
                            cfg: new_adv.clone(),
                        },
                    )
                    .await;
                let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
                if let Err(e) = conn
                    .call_method(
                        Some("org.bluez"),
                        ADAPTER_PATH,
                        Some("org.bluez.LEAdvertisingManager1"),
                        "RegisterAdvertisement",
                        &(ObjectPath::from_static_str_unchecked(ADV_PATH), empty_opts),
                    )
                    .await
                {
                    eprintln!("cz-unleashed: BlueZ RegisterAdvertisement: {e}");
                    let _ = conn
                        .object_server()
                        .remove::<PeripheralAdvObj, _>(ADV_PATH)
                        .await;
                } else {
                    adv_registered = true;
                    cur_adv_cfg = Some(new_adv);
                }
            }

            {
                let mut ps = peer_state.lock().unwrap();
                ps.adv_registered = adv_registered;
                ps.update_badge(&client);
            }
            continue;
        }

        if line.starts_with("beacon ") {
            if line == "beacon off" {
                qemu_wants_bcn = false;
                if bcn_registered {
                    let _ = conn
                        .call_method(
                            Some("org.bluez"),
                            ADAPTER_PATH,
                            Some("org.bluez.LEAdvertisingManager1"),
                            "UnregisterAdvertisement",
                            &(ObjectPath::from_static_str_unchecked(BCN_PATH),),
                        )
                        .await;
                    let _ = conn.object_server().remove::<BroadcastAdvObj, _>(BCN_PATH).await;
                    bcn_registered = false;
                    cur_bcn_cfg = None;
                }
                let has_conn = {
                    let mut ps = peer_state.lock().unwrap();
                    ps.bcn_registered = false;
                    ps.update_badge(&client);
                    !ps.connected_devs.is_empty() || client.is_busy_or_connected()
                };
                if !qemu_wants_adv && !has_conn {
                    schedule_idle(&idle_seq, &async_tx, RADIO_IDLE_RELEASE_SEC);
                }
                continue;
            }

            qemu_wants_bcn = true;
            let has_conn = !peer_state.lock().unwrap().connected_devs.is_empty()
                || client.is_busy_or_connected();
            if qemu_wants_adv || adv_registered || has_conn {
                continue;
            }
            if last_bcn_ts
                .is_some_and(|t| t.elapsed() < Duration::from_millis(BEACON_MIN_INTERVAL_MS))
            {
                continue;
            }
            let kv = parse_kv(&line);
            let ad = parse_ad_structures(kv.get("data").map(String::as_str).unwrap_or(""));
            if ad.uuids.is_empty()
                && ad.mfg.is_empty()
                && ad.service_data.is_empty()
                && ad.name.is_none()
            {
                continue;
            }
            let new_bcn = AdvConfig {
                adv_type: "broadcast".to_string(),
                name: ad.name.unwrap_or_default(),
                uuids: ad.uuids,
                appearance: ad.appearance.unwrap_or(0),
                mfg: ad.mfg,
                service_data: ad.service_data,
            };
            if bcn_registered && cur_bcn_cfg.as_ref() == Some(&new_bcn) {
                continue;
            }
            idle_seq.fetch_add(1, Ordering::SeqCst);
            if !radio.acquire() {
                continue;
            }
            if bcn_registered {
                let _ = conn
                    .call_method(
                        Some("org.bluez"),
                        ADAPTER_PATH,
                        Some("org.bluez.LEAdvertisingManager1"),
                        "UnregisterAdvertisement",
                        &(ObjectPath::from_static_str_unchecked(BCN_PATH),),
                    )
                    .await;
                let _ = conn.object_server().remove::<BroadcastAdvObj, _>(BCN_PATH).await;
                bcn_registered = false;
            }
            let _ = conn
                .object_server()
                .at(
                    BCN_PATH,
                    BroadcastAdvObj {
                        cfg: new_bcn.clone(),
                    },
                )
                .await;
            let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
            if conn
                .call_method(
                    Some("org.bluez"),
                    ADAPTER_PATH,
                    Some("org.bluez.LEAdvertisingManager1"),
                    "RegisterAdvertisement",
                    &(ObjectPath::from_static_str_unchecked(BCN_PATH), empty_opts),
                )
                .await
                .is_ok()
            {
                bcn_registered = true;
                cur_bcn_cfg = Some(new_bcn);
                last_bcn_ts = Some(Instant::now());
            } else {
                let _ = conn.object_server().remove::<BroadcastAdvObj, _>(BCN_PATH).await;
            }
            let mut ps = peer_state.lock().unwrap();
            ps.bcn_registered = bcn_registered;
            ps.update_badge(&client);
        }
    }

    // Clean teardown
    if bcn_registered {
        let _ = conn
            .call_method(
                Some("org.bluez"),
                ADAPTER_PATH,
                Some("org.bluez.LEAdvertisingManager1"),
                "UnregisterAdvertisement",
                &(ObjectPath::from_static_str_unchecked(BCN_PATH),),
            )
            .await;
    }
    if adv_registered {
        let _ = conn
            .call_method(
                Some("org.bluez"),
                ADAPTER_PATH,
                Some("org.bluez.LEAdvertisingManager1"),
                "UnregisterAdvertisement",
                &(ObjectPath::from_static_str_unchecked(ADV_PATH),),
            )
            .await;
    }
    if app_registered {
        let _ = conn
            .call_method(
                Some("org.bluez"),
                ADAPTER_PATH,
                Some("org.bluez.GattManager1"),
                "UnregisterApplication",
                &(ObjectPath::from_static_str_unchecked(APP_ROOT),),
            )
            .await;
    }
    if agent_registered {
        let _ = conn
            .call_method(
                Some("org.bluez"),
                "/org/bluez",
                Some("org.bluez.AgentManager1"),
                "UnregisterAgent",
                &(ObjectPath::from_static_str_unchecked(AGENT_PATH),),
            )
            .await;
    }
    if radio.is_active() {
        set_adapter_prop(&conn, "Discoverable", Value::from(false)).await;
    }
    peer_state.lock().unwrap().restore_guest_sleep();
    client.close();
    radio.release();
    write_ble_status(device_dir, "OFF");
    let _ = InterfaceName::from_static_str("org.bluez.GattService1");
    0
}
