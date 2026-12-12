//! Web VNC: the Kali desktop in a browser tab.
//!
//! The Desktop page runs noVNC. Its WebSocket ends here, behind the Web KVM PIN,
//! and is carried to wayvnc on the device. While a tab is open, the desktop runs
//! with wayvnc on 127.0.0.1 only, even when Remote VNC is off: nothing new is
//! reachable from the network. The desktop stops a while after the last tab closes.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The noVNC copy under the assets folder. The version is in the URL, so a
/// browser can keep the files: a new noVNC comes with a new folder name.
pub const NOVNC_DIR: &str = "novnc-1.6.0";

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const VNC_ADDRS: [&str; 2] = ["127.0.0.1:5900", "10.55.0.1:5900"];
/// Starting the desktop from cold takes a few seconds on the CardputerZero.
const START_WAIT: Duration = Duration::from_secs(25);
/// A reload or a page change should not stop and start the desktop.
const STOP_AFTER: Duration = Duration::from_secs(30);
/// A larger frame from the browser is not noVNC.
const MAX_FRAME: u64 = 1 << 24;
const DESKTOP_CTL: &str = "/usr/bin/cz-desktop-ctl";

/// Open Desktop tabs, and a count of closes, so a stop waits for the last one.
static SESSIONS: AtomicUsize = AtomicUsize::new(0);
/// Open Desktop tabs on a computer with a keyboard and a mouse or touchpad.
static KEYBOARD_TABS: AtomicUsize = AtomicUsize::new(0);
/// A Desktop tab without a keyboard opened, and the device has not yet offered
/// its own keyboard for it.
static TOUCH_TAB: AtomicBool = AtomicBool::new(false);
static CLOSES: AtomicU64 = AtomicU64::new(0);

/// `Sec-WebSocket-Accept` for a `Sec-WebSocket-Key` (RFC 6455).
pub fn accept_key(key: &str) -> String {
    use base64::Engine;
    let digest = sha1(format!("{}{WS_GUID}", key.trim()).as_bytes());
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// SHA-1, for the WebSocket handshake only: a handshake check, not a secret.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t =
                a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The wayvnc login, for the Desktop page to log in with. Only a browser that
/// has entered the PIN can ask for it, and the PIN guards the desktop anyway.
pub fn login_json() -> String {
    let path = crate::xdg::config_dir().join("czctl/wayvnc/config");
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let value = |key: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_default()
    };
    format!(
        "{{\"username\":\"{}\",\"password\":\"{}\"}}",
        json_escape(&value("username")),
        json_escape(&value("password"))
    )
}

fn json_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A file of the noVNC copy, by the path after `/novnc-<version>/`. None for
/// anything outside it, or anything but a script.
pub fn novnc_file(assets: &Path, rel: &str) -> Option<Vec<u8>> {
    let safe = !rel.is_empty()
        && rel.ends_with(".js")
        && !rel.split('/').any(|part| part.is_empty() || part.starts_with('.'))
        && rel.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b));
    if !safe {
        return None;
    }
    std::fs::read(assets.join(NOVNC_DIR).join(rel)).ok()
}

/// Ask for the desktop, or say it is no longer wanted. The script runs the
/// desktop for any of HDMI, Remote VNC, or a Desktop tab.
fn want_desktop(on: bool) {
    if !Path::new(DESKTOP_CTL).exists() {
        return;
    }
    let _ = Command::new(DESKTOP_CTL)
        .args(["web-vnc", if on { "on" } else { "off" }])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// The flag a Desktop tab leaves while it is open.
fn web_flag() -> PathBuf {
    let run = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    run.join("cz-desktop-web")
}

/// True while a Desktop tab is open on a computer, which has its own keyboard.
pub fn keyboard_tab_open() -> bool {
    KEYBOARD_TABS.load(Ordering::SeqCst) > 0
}

/// True once after a Desktop tab opened on a phone or tablet.
pub fn take_touch_tab() -> bool {
    TOUCH_TAB.swap(false, Ordering::SeqCst)
}

/// A flag left by a czctl that stopped while a tab was open: nothing serves that
/// tab now, so the desktop it asked for is no longer wanted.
pub fn reset() {
    if SESSIONS.load(Ordering::SeqCst) == 0 && web_flag().exists() {
        std::thread::spawn(|| want_desktop(false));
    }
}

fn session_end() {
    let close = CLOSES.fetch_add(1, Ordering::SeqCst) + 1;
    if SESSIONS.fetch_sub(1, Ordering::SeqCst) == 1 {
        std::thread::spawn(move || {
            std::thread::sleep(STOP_AFTER);
            if SESSIONS.load(Ordering::SeqCst) == 0 && CLOSES.load(Ordering::SeqCst) == close {
                eprintln!("web vnc        last tab closed: desktop no longer wanted");
                want_desktop(false);
            }
        });
    }
}

fn connect_vnc(deadline: Instant) -> Option<TcpStream> {
    loop {
        for addr in VNC_ADDRS {
            let addr: SocketAddr = addr.parse().ok()?;
            if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
                return Some(s);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Answer the WebSocket upgrade, start the desktop, and carry bytes both ways
/// until either side closes.
pub fn bridge(ws: TcpStream, key: &str, protocols: &str, keyboard: bool) -> std::io::Result<()> {
    eprintln!(
        "web vnc        tab opened, {}",
        if keyboard { "with a keyboard" } else { "touch only" }
    );
    if keyboard {
        KEYBOARD_TABS.fetch_add(1, Ordering::SeqCst);
    } else {
        TOUCH_TAB.store(true, Ordering::SeqCst);
    }
    let result = carry(ws, key, protocols);
    if keyboard {
        KEYBOARD_TABS.fetch_sub(1, Ordering::SeqCst);
    } else {
        // Closed before the desktop came up: nothing to offer any more.
        TOUCH_TAB.store(false, Ordering::SeqCst);
    }
    result
}

fn carry(mut ws: TcpStream, key: &str, protocols: &str) -> std::io::Result<()> {
    let binary = protocols.split(',').any(|p| p.trim() == "binary");
    write!(
        ws,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n{}\r\n",
        accept_key(key),
        if binary { "Sec-WebSocket-Protocol: binary\r\n" } else { "" }
    )?;
    ws.flush()?;

    SESSIONS.fetch_add(1, Ordering::SeqCst);
    want_desktop(true);
    let Some(vnc) = connect_vnc(Instant::now() + START_WAIT) else {
        eprintln!("web vnc        the desktop did not start");
        let _ = write_frame(&mut ws, 0x8, &close_payload(1011, "The desktop did not start."));
        session_end();
        return Ok(());
    };
    let _ = vnc.set_nodelay(true);
    let _ = ws.set_nodelay(true);

    let ws_out = Arc::new(Mutex::new(ws.try_clone()?));
    let mut vnc_in = vnc.try_clone()?;
    let out = ws_out.clone();
    let ws_peer = ws.try_clone()?;
    let pump = std::thread::Builder::new().name("web-vnc-out".into()).spawn(move || {
        let _ = vnc_to_ws(&mut vnc_in, &out);
        // wayvnc is gone: close the tab's socket, which ends the loop below.
        let _ = write_frame(&mut *out.lock().unwrap_or_else(|e| e.into_inner()), 0x8, &[]);
        let _ = ws_peer.shutdown(Shutdown::Both);
    })?;

    let mut vnc_out = vnc.try_clone()?;
    let _ = ws_to_vnc(&mut ws, &mut vnc_out, &ws_out);
    let _ = vnc.shutdown(Shutdown::Both);
    let _ = pump.join();
    eprintln!("web vnc        tab closed");
    session_end();
    Ok(())
}

fn close_payload(code: u16, reason: &str) -> Vec<u8> {
    let mut p = code.to_be_bytes().to_vec();
    p.extend_from_slice(reason.as_bytes());
    p
}

fn write_frame(w: &mut impl Write, opcode: u8, data: &[u8]) -> std::io::Result<()> {
    let mut head = vec![0x80 | opcode];
    match data.len() {
        n if n < 126 => head.push(n as u8),
        n if n <= 0xFFFF => {
            head.push(126);
            head.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            head.push(127);
            head.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    head.extend_from_slice(data);
    w.write_all(&head)?;
    w.flush()
}

/// One frame from the browser: its opcode and unmasked payload. None at the end.
fn read_frame(r: &mut impl Read) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 2];
    if let Err(e) = r.read_exact(&mut head) {
        return if e.kind() == std::io::ErrorKind::UnexpectedEof { Ok(None) } else { Err(e) };
    }
    let opcode = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    let mut len = u64::from(head[1] & 0x7F);
    if len == 126 {
        let mut b = [0u8; 2];
        r.read_exact(&mut b)?;
        len = u64::from(u16::from_be_bytes(b));
    } else if len == 127 {
        let mut b = [0u8; 8];
        r.read_exact(&mut b)?;
        len = u64::from_be_bytes(b);
    }
    if len > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut mask = [0u8; 4];
    if masked {
        r.read_exact(&mut mask)?;
    }
    let mut data = vec![0u8; len as usize];
    r.read_exact(&mut data)?;
    if masked {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok(Some((opcode, data)))
}

fn ws_to_vnc(
    ws: &mut TcpStream,
    vnc: &mut TcpStream,
    ws_out: &Arc<Mutex<TcpStream>>,
) -> std::io::Result<()> {
    while let Some((opcode, data)) = read_frame(ws)? {
        match opcode {
            0x0..=0x2 => vnc.write_all(&data)?,
            0x8 => {
                let mut out = ws_out.lock().unwrap_or_else(|e| e.into_inner());
                let _ = write_frame(&mut *out, 0x8, &data);
                break;
            }
            0x9 => {
                let mut out = ws_out.lock().unwrap_or_else(|e| e.into_inner());
                write_frame(&mut *out, 0xA, &data)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Login methods noVNC can finish on a plain `http://` page: no security (1)
/// and the VNC password (2), which noVNC does in JavaScript. Without HTTPS the
/// browser keeps WebCrypto from the page, and the others need it: Apple's (30)
/// for AES, RSA-AES (5, 6, 129) for RSA, VeNCrypt (19) for TLS.
const PAGE_CAN_LOG_IN: [u8; 2] = [1, 2];

/// The server's list of login methods, less those the page cannot finish. The
/// list is unchanged when that would leave none: noVNC then says why.
fn usable_logins(types: &[u8]) -> Vec<u8> {
    let kept: Vec<u8> = types.iter().copied().filter(|t| PAGE_CAN_LOG_IN.contains(t)).collect();
    if kept.is_empty() {
        types.to_vec()
    } else {
        kept
    }
}

fn vnc_to_ws(vnc: &mut TcpStream, out: &Arc<Mutex<TcpStream>>) -> std::io::Result<()> {
    let send = |data: &[u8]| -> std::io::Result<()> {
        let mut ws = out.lock().unwrap_or_else(|e| e.into_inner());
        write_frame(&mut *ws, 0x2, data)
    };
    // The handshake as far as the list of login methods: "RFB 003.008\n", then
    // a count and the methods. RFB 3.3 has the server pick, so there is no list.
    let mut version = [0u8; 12];
    vnc.read_exact(&mut version)?;
    send(&version)?;
    if &version[..11] != b"RFB 003.003" {
        let mut count = [0u8; 1];
        vnc.read_exact(&mut count)?;
        let mut types = vec![0u8; usize::from(count[0])];
        vnc.read_exact(&mut types)?;
        let list = usable_logins(&types);
        let mut msg = vec![list.len() as u8];
        msg.extend_from_slice(&list);
        send(&msg)?;
    }
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = vnc.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        send(&buf[..n])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_the_rfc_6455_handshake_example() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn sha1_matches_known_digests() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = vec![b'a'; 1000];
        assert_eq!(hex(sha1(&long)), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn keeps_only_logins_a_plain_http_page_can_finish() {
        // VeNCrypt (19), RSA-AES (5, 6, 129), Apple (30), VNC password (2).
        assert_eq!(usable_logins(&[19, 129, 5, 30, 2]), vec![2]);
        assert_eq!(usable_logins(&[19, 129]), vec![19, 129]);
    }

    #[test]
    fn frames_round_trip_with_a_mask() {
        let mut wire = vec![0x82, 0x80 | 5, 1, 2, 3, 4];
        wire.extend(b"hello".iter().enumerate().map(|(i, b)| b ^ [1, 2, 3, 4][i % 4]));
        let (op, data) = read_frame(&mut wire.as_slice()).unwrap().unwrap();
        assert_eq!((op, data.as_slice()), (2, &b"hello"[..]));
        let mut out = Vec::new();
        write_frame(&mut out, 2, &[7u8; 300]).unwrap();
        assert_eq!(&out[..4], &[0x82, 126, 1, 44]);
    }

    #[test]
    fn serves_only_scripts_inside_the_novnc_copy() {
        let dir = std::env::temp_dir().join(format!("cz-novnc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(NOVNC_DIR).join("core")).unwrap();
        std::fs::write(dir.join(NOVNC_DIR).join("core/rfb.js"), b"x").unwrap();
        assert_eq!(novnc_file(&dir, "core/rfb.js").as_deref(), Some(&b"x"[..]));
        assert!(novnc_file(&dir, "../core/rfb.js").is_none());
        assert!(novnc_file(&dir, "core/../core/rfb.js").is_none());
        assert!(novnc_file(&dir, "/etc/passwd.js").is_none());
        assert!(novnc_file(&dir, "core/rfb.html").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
