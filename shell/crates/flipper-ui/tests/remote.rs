//! The browser view's wire protocol, exercised over a real socket.
//!
//! Only built with `--features remote`.

#![cfg(feature = "remote")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use flipper_ui::pixel::{Gray8, Rect};
use flipper_ui::platform::{Frame, FrameSink, InputSource};
use flipper_ui::remote::RemoteView;
use flipper_ui::{FlipperKey, PANEL_H, PANEL_W};

fn view() -> RemoteView {
    RemoteView::bind(
        "127.0.0.1:0",
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/remote"),
    )
    .expect("bind")
}

fn request(addr: std::net::SocketAddr, request: &str) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request.as_bytes()).expect("write");
    let mut reader = BufReader::new(stream);

    let mut status = String::new();
    reader.read_line(&mut status).expect("status line");
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("header");
        if line.trim_end().is_empty() {
            break;
        }
    }
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("body");
    (status, body)
}

/// The next chunk that carries a frame, with its size. A zero-area chunk is the heartbeat.
fn next_frame(reader: &mut impl BufRead) -> (usize, Vec<u8>) {
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("chunk size");
        let size = usize::from_str_radix(line.trim_end(), 16).expect("hex chunk size");
        let mut body = vec![0; size];
        reader.read_exact(&mut body).expect("chunk body");
        let mut crlf = [0; 2];
        reader.read_exact(&mut crlf).expect("chunk end");
        if body[4..8] != [0; 4] {
            return (size, body);
        }
    }
}

#[test]
fn a_request_head_has_a_limit() {
    let view = view();
    let long = "a".repeat(1024);
    let cookies = format!("Cookie: {long}\r\n");
    for (count, code) in [(8, "200"), (16, "431")] {
        let head = format!("GET / HTTP/1.1\r\n{}", cookies.repeat(count));
        // Nothing may stay unread, or the close takes the answer with it.
        let text = if count == 8 { format!("{head}\r\n") } else { head[..16 * 1024].into() };
        let (status, _) = request(view.addr(), &text);
        assert!(status.contains(code), "{count} KiB: {status}");
    }
    let (status, _) = request(view.addr(), &long.repeat(16));
    assert!(status.contains("431"), "{status}");
}

#[test]
fn serves_the_page_and_the_device_photo() {
    let view = view();
    let addr = view.addr();

    let (status, body) = request(addr, "GET / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(status.contains("200"), "page status: {status}");
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("<canvas id=\"panel\""), "page has the panel canvas");
    // Every key of the CardputerZero keyboard is drawn, and clickable by its id,
    // and so are the buttons beside the screen.
    let keys = "1 2 3 4 5 6 7 8 9 0 del sym q w e r t y u i o p shift a s d f g h j k l ok \
                fn ctrl alt z x c v b n m space esc tab";
    for key in keys.split_whitespace() {
        assert!(page.contains(&format!("id=\"key-{key}\"")), "the page has no key-{key}");
    }
    for ctl in ["up", "down", "left", "right", "ok", "apps", "enter", "esc"] {
        assert!(page.contains(&format!("id=\"ctl-{ctl}\"")), "the page has no ctl-{ctl}");
    }
    assert!(page.contains("fetch('input' + FLIPPER_VIEWER"), "the page sends keys to /input");
}

/// With nobody watching, a commit must do no work. That is what lets the view be
/// compiled into flipctl without being a tax when unused.
#[test]
fn commits_are_free_while_unwatched() {
    let mut view = view();
    assert_eq!(view.viewers(), 0);

    let pixels = vec![Gray8::WHITE; usize::from(PANEL_W) * usize::from(PANEL_H)];
    view.commit(Frame::new(&pixels, PANEL_W, PANEL_H), Rect::new(0, 0, PANEL_W, PANEL_H))
        .expect("commit");
    assert_eq!(view.viewers(), 0);
}

/// A viewer gets a whole frame, header first, as soon as one is available.
///
/// Whole frames rather than damaged regions: a single shared damage accumulator
/// is drained by whichever viewer reads first, so a second viewer or a reconnect
/// would get a partial screen. 36 KB at 30fps is affordable; a wrong screen is
/// not.
#[test]
fn streams_whole_frames_with_a_header() {
    let mut view = view();
    let addr = view.addr();

    let mut pixels = vec![Gray8::WHITE; usize::from(PANEL_W) * usize::from(PANEL_H)];
    pixels[0] = Gray8::BLACK;

    // Damage accumulated while unwatched.
    view.commit(Frame::new(&pixels, PANEL_W, PANEL_H), Rect::new(0, 0, 10, 10))
        .expect("unwatched commit");

    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(b"GET /stream HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
    stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    let mut reader = BufReader::new(stream);

    let mut status = String::new();
    reader.read_line(&mut status).expect("status");
    assert!(status.contains("200"), "stream status: {status}");
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("header");
        if line.trim_end().is_empty() {
            break;
        }
    }

    // Wait for the server to register the viewer before committing.
    for _ in 0..100 {
        if view.viewers() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(view.viewers(), 1, "the stream must register as a viewer");

    view.commit(Frame::new(&pixels, PANEL_W, PANEL_H), Rect::new(20, 20, 8, 4))
        .expect("watched commit");

    let (size, body) = next_frame(&mut reader);

    let x = u16::from_le_bytes([body[0], body[1]]);
    let y = u16::from_le_bytes([body[2], body[3]]);
    let w = u16::from_le_bytes([body[4], body[5]]);
    let h = u16::from_le_bytes([body[6], body[7]]);

    assert_eq!((x, y), (0, 0), "whole frames always start at the origin");
    assert_eq!((w, h), (PANEL_W, PANEL_H), "a whole frame, not a sub-region");
    assert_eq!(size, 8 + usize::from(w) * usize::from(h) * 2, "header plus w*h*2 RGB565 bytes");
    assert_eq!(
        u16::from_le_bytes([body[8], body[9]]),
        Gray8::BLACK.0,
        "the ink pixel at (0,0) came through"
    );
}

/// A POST becomes a key event on the same queue the buttons feed.
#[test]
fn input_posts_become_key_events() {
    let mut view = view();
    let addr = view.addr();

    for (key, down) in [(FlipperKey::View, true), (FlipperKey::Run, false)] {
        let body = format!("{{\"key\":\"{}\",\"down\":{down}}}", key.name());
        let mut stream = TcpStream::connect(addr).expect("connect");
        write!(
            stream,
            "POST /input HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .expect("write");
        drop(stream);

        let mut got = None;
        for _ in 0..100 {
            if let Some(event) = view.poll() {
                got = Some(event);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let event = got.expect("the POST should have produced an event");
        assert_eq!(event.key, key);
        assert_eq!(event.down, down);
    }

    // An unknown key name is ignored rather than crashing the connection.
    let body = "{\"key\":\"del\",\"down\":true}";
    let mut stream = TcpStream::connect(addr).expect("connect");
    write!(
        stream,
        "POST /input HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .expect("write");
    drop(stream);
    std::thread::sleep(Duration::from_millis(100));
    assert!(view.poll().is_none(), "there is no Del key");
}

/// Two browsers share one keyboard. A key stays down for as long as one of them holds
/// it, and one that disappears holds nothing.
#[test]
fn each_viewer_lets_go_of_its_own_keys_only() {
    let mut view = view();
    let addr = view.addr();
    let wait_for = |view: &mut RemoteView, viewers: usize| {
        let mut pixels = vec![Gray8::WHITE; usize::from(PANEL_W) * usize::from(PANEL_H)];
        for _ in 0..200 {
            if view.viewers() == viewers {
                return;
            }
            // A changed screen is sent, which is how a viewer that left is noticed.
            pixels[0].0 ^= 1;
            let all = Rect::new(0, 0, PANEL_W, PANEL_H);
            view.commit(Frame::new(&pixels, PANEL_W, PANEL_H), all).expect("commit");
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never {viewers} viewers");
    };
    let open = |id: u32| {
        let mut stream = TcpStream::connect(addr).expect("connect");
        write!(stream, "GET /stream?viewer={id} HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
        stream
    };
    let edge = |view: &mut RemoteView| view.poll_raw().map(|ev| (ev.evdev, ev.down));
    let send = |id: u32, evdev: u16, down: bool| {
        let body = format!("{{\"evdev\":{evdev},\"down\":{down}}}");
        let post = format!(
            "POST /input?viewer={id} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert!(request(addr, &post).0.contains("200"));
    };
    let press = |view: &mut RemoteView, id: u32, evdev: u16| {
        send(id, evdev, true);
        assert_eq!((edge(view), edge(view)), (Some((evdev, true)), None));
    };
    const CTRL: u16 = 29;
    const X: u16 = 45;

    let first = open(1);
    let second = open(2);
    wait_for(&mut view, 2);

    // The viewer is still there, so only the tap itself can release the key.
    for tap in [r#""tap":true"#, r#""tap" : true"#] {
        let body = format!(r#"{{"evdev":{X},"down":true,{tap},"ch":"x"}}"#);
        let post = format!(
            "POST /input?viewer=1 HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert!(request(addr, &post).0.contains("200"));
        let mut next = || view.poll_raw().map(|ev| (ev.evdev, ev.down, ev.ch, ev.cancelled));
        assert_eq!(next(), Some((X, true, Some('x'), false)));
        assert_eq!(next(), Some((X, false, None, false)));
        assert_eq!(next(), None);
    }

    press(&mut view, 1, CTRL);
    press(&mut view, 2, CTRL);
    send(1, CTRL, false);
    assert_eq!(edge(&mut view), None);
    send(2, CTRL, false);
    assert_eq!((edge(&mut view), edge(&mut view)), (Some((CTRL, false)), None));

    press(&mut view, 1, CTRL);
    press(&mut view, 1, X);
    press(&mut view, 2, X);

    drop(first);
    wait_for(&mut view, 1);
    assert_eq!((edge(&mut view), edge(&mut view)), (Some((CTRL, false)), None));

    drop(second);
    wait_for(&mut view, 0);
    assert_eq!((edge(&mut view), edge(&mut view)), (Some((X, false)), None));
}

#[test]
fn a_late_press_is_dropped_with_its_release() {
    let mut view = view();
    let addr = view.addr();
    let send = |body: &str| {
        let post = format!(
            "POST /input?viewer=1 HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert!(request(addr, &post).0.contains("200"));
    };
    let edge = |view: &mut RemoteView| view.poll_raw().map(|ev| (ev.evdev, ev.down));

    // Five seconds before the device's clock started, wrapped as the page wraps it.
    let late = u32::MAX - 5000;
    send(&format!(r#"{{"evdev":108,"down":true,"t":{late}}}"#));
    send(r#"{"evdev":108,"down":false}"#);
    send(&format!(r#"{{"evdev":45,"down":true,"tap":true,"t":{late}}}"#));
    assert_eq!(edge(&mut view), None, "the late press, its release and the tap are gone");

    send(r#"{"evdev":108,"down":true,"t":0}"#);
    send(r#"{"evdev":108,"down":false}"#);
    send(r#"{"evdev":45,"down":true}"#);
    send(r#"{"evdev":45,"down":false}"#);
    let got: Vec<_> = std::iter::from_fn(|| edge(&mut view)).collect();
    assert_eq!(got, [(108, true), (108, false), (45, true), (45, false)]);
}

/// The shell commits the same screen over and over while an app is in front.
#[test]
fn an_unchanged_screen_is_sent_once() {
    let mut view = view();
    let mut stream = TcpStream::connect(view.addr()).expect("connect");
    stream.write_all(b"GET /stream HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
    stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    for _ in 0..100 {
        if view.viewers() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut pixels = vec![Gray8::WHITE; usize::from(PANEL_W) * usize::from(PANEL_H)];
    let all = Rect::new(0, 0, PANEL_W, PANEL_H);
    for last in [Gray8::WHITE, Gray8::BLACK] {
        pixels[0] = last;
        for _ in 0..4 {
            view.commit(Frame::new(&pixels, PANEL_W, PANEL_H), all).expect("commit");
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        reader.read_line(&mut line).expect("header");
    }
    let mut first_pixels = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line).expect("chunk size");
        let size = usize::from_str_radix(line.trim_end(), 16).expect("hex");
        let mut chunk = vec![0; size + 2];
        reader.read_exact(&mut chunk).expect("chunk");
        // The heartbeat of a still screen, after the one that starts the stream.
        if size == 8 {
            if first_pixels.is_empty() {
                continue;
            }
            break;
        }
        first_pixels.push(u16::from_le_bytes([chunk[8], chunk[9]]));
    }
    assert_eq!(first_pixels, [Gray8::WHITE.0, Gray8::BLACK.0]);
}

#[test]
fn the_page_is_told_at_once_when_the_panel_goes_dark() {
    let view = view();
    view.set_dark(true);
    let mut stream = TcpStream::connect(view.addr()).expect("connect");
    stream.write_all(b"GET /stream HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
    stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        reader.read_line(&mut line).expect("header");
    }
    let mut heartbeat = || {
        let mut chunk = [0; 13];
        reader.read_exact(&mut chunk).expect("heartbeat");
        assert_eq!(&chunk[..3], b"8\r\n");
        assert_eq!(chunk[7..9], [0, 0], "no width: not a frame");
        u16::from_le_bytes([chunk[9], chunk[10]])
    };
    assert_eq!(heartbeat(), 1, "a viewer that joins a dark panel");
    for dark in [false, true] {
        let changed = std::time::Instant::now();
        view.set_dark(dark);
        while heartbeat() != u16::from(dark) {}
        assert!(changed.elapsed() < Duration::from_millis(500), "waited for the next beat");
    }
}

/// The case a shared damage accumulator got wrong: a viewer that connects after
/// another has already drained it must still receive a complete screen.
#[test]
fn a_second_viewer_also_gets_a_whole_frame() {
    let mut view = view();
    let addr = view.addr();

    let mut pixels = vec![Gray8::WHITE; usize::from(PANEL_W) * usize::from(PANEL_H)];
    pixels[0] = Gray8::BLACK;

    let mut first_frames = Vec::new();
    for round in 0..2 {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream.write_all(b"GET /stream HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
        stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        let mut reader = BufReader::new(stream);

        let mut line = String::new();
        reader.read_line(&mut line).expect("status");
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).expect("header");
            if header.trim_end().is_empty() {
                break;
            }
        }

        for _ in 0..100 {
            if view.viewers() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        view.commit(Frame::new(&pixels, PANEL_W, PANEL_H), Rect::new(0, 0, PANEL_W, PANEL_H))
            .expect("commit");

        let (_, body) = next_frame(&mut reader);
        let w = u16::from_le_bytes([body[4], body[5]]);
        let h = u16::from_le_bytes([body[6], body[7]]);
        first_frames.push((round, w, h));
        drop(reader);
        for _ in 0..100 {
            if view.viewers() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    assert_eq!(
        first_frames,
        vec![(0, PANEL_W, PANEL_H), (1, PANEL_W, PANEL_H)],
        "both viewers must receive a complete screen"
    );
}

#[test]
fn pin_auth_gates_stream_and_input_blocks_csrf_and_unbinds_on_drop() {
    use flipper_ui::remote::AuthConfig;

    let mut view = RemoteView::bind_secured(
        &["127.0.0.1:0"],
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/remote"),
        Some(AuthConfig::new("654321".into(), true)),
    )
    .expect("bind secured");
    let addr = view.addr();
    let host = format!("127.0.0.1:{}", addr.port());

    // 1. Unauthenticated `/` serves the PIN login gate, not the KVM canvas.
    let (status, body) = request(addr, &format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    assert!(status.contains("200"), "login gate status: {status}");
    let html = String::from_utf8_lossy(page_slice(&body));
    assert!(html.contains("Web KVM Locked"), "should serve PIN login gate");
    assert!(!html.contains("<canvas id=\"panel\""), "must not leak KVM page before login");

    // 2. Unauthenticated `/stream` and `/input` are rejected with 401.
    let (st_stream, _) = request(addr, &format!("GET /stream HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    assert!(st_stream.contains("401"), "unauth stream must 401: {st_stream}");
    let payload = "{\"key\":\"ok\",\"down\":true}";
    let (st_in, _) = request(
        addr,
        &format!(
            "POST /input HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
    );
    assert!(st_in.contains("401"), "unauth input must 401: {st_in}");
    assert!(view.poll().is_none(), "unauthenticated POST must not inject keys");

    // 3. DNS-rebinding Host header is rejected with 403.
    let (st_rebind, _) = request(addr, "GET / HTTP/1.1\r\nHost: evil.example.com\r\n\r\n");
    assert!(st_rebind.contains("403"), "rebinding Host must 403: {st_rebind}");

    // 4. Login with valid PIN issues HttpOnly SameSite=Strict session cookie.
    let login_body = "{\"pin\":\"654321\"}";
    let mut stream = TcpStream::connect(addr).expect("connect login");
    write!(
        stream,
        "POST /login HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Length: {}\r\n\r\n{login_body}",
        login_body.len()
    )
    .expect("write login");
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("login status");
    assert!(status_line.contains("200"), "valid PIN should succeed: {status_line}");
    let mut cookie = String::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).expect("hdr");
        let ht = h.trim_end();
        if ht.is_empty() {
            break;
        }
        if let Some((_, v)) =
            ht.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        {
            cookie = v.split(';').next().unwrap_or("").trim().to_string();
            assert!(v.contains("HttpOnly") && v.contains("SameSite=Strict"));
        }
    }
    assert!(cookie.starts_with("cz_kvm="), "expected session cookie, got {cookie}");

    let ws = format!("GET /terminal/ws?session=term1 HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n");
    let origin = format!("Origin: http://{host}\r\n");
    let login = format!("Cookie: {cookie}\r\n");
    assert!(request(addr, &format!("{ws}{origin}\r\n")).0.contains("401"));
    assert!(request(addr, &format!("{ws}{login}\r\n")).0.contains("403"));
    assert!(request(addr, &format!("{ws}{login}Origin: https://{host}\r\n\r\n")).0.contains("403"));
    let invalid = ws.replace("term1", "term7");
    assert!(request(addr, &format!("{invalid}{login}{origin}\r\n")).0.contains("400"));
    for path in ["terminal", "terminal/xterm.js", "terminal/addon-fit.js", "terminal/xterm.css"] {
        let req = format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n{login}\r\n");
        let (code, contents) = request(addr, &req);
        assert!(code.contains("200") && !contents.is_empty());
    }
    // Even a loopback peer on a public demo server cannot attach a shell.
    let demo = RemoteView::bind("127.0.0.1:0", Default::default()).unwrap();
    assert!(request(demo.addr(), &format!("{ws}{origin}\r\n")).0.contains("403"));

    // A valid HTTP login cannot receive or answer a password prompt.
    assert!(view.offer_approval(flipper_ui::admin::Action::Reboot, false).is_none());
    for endpoint in ["GET /sudo/events", "POST /sudo/answer", "POST /sudo/cancel"] {
        let req = format!("{endpoint} HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nX-Forwarded-Proto: https\r\n\r\n");
        assert!(request(addr, &req).0.contains("403"));
    }

    // 5. Cross-origin POST even with valid cookie is blocked (403).
    let (st_csrf, _) = request(
        addr,
        &format!(
            "POST /input HTTP/1.1\r\nHost: {host}\r\nOrigin: http://attacker.invalid\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
    );
    assert!(st_csrf.contains("403"), "cross-origin POST must 403: {st_csrf}");
    assert!(view.poll().is_none());

    // 6. Same-origin authenticated POST /input succeeds.
    let (st_ok, _) = request(
        addr,
        &format!(
            "POST /input HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        ),
    );
    assert!(st_ok.contains("200"), "authenticated POST /input must 200: {st_ok}");
    assert_eq!(view.poll().map(|e| e.key), Some(FlipperKey::Ok));

    // 7. Dropping RemoteView immediately closes the TCP listener so the port can be rebound.
    drop(view);
    for _ in 0..50 {
        if std::net::TcpListener::bind(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("listener port {addr} remained bound after dropping RemoteView");
}

fn page_slice(b: &[u8]) -> &[u8] {
    b
}

#[test]
fn https_approval_requires_pin_origin_and_one_live_request() {
    use flipper_ui::{
        admin::Action,
        remote::{Answer, AuthConfig},
    };
    use rustls::{
        pki_types::{pem::PemObject, CertificateDer},
        ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    };
    use std::{fs, process::Command, sync::Arc};

    // Generate an ephemeral localhost identity. Never ship a private key.
    let tmp = Command::new("mktemp").arg("-d").output().unwrap();
    assert!(tmp.status.success());
    let dir = std::path::PathBuf::from(String::from_utf8(tmp.stdout).unwrap().trim());
    let config = || AuthConfig::new("654321".into(), true).with_tls(&dir);
    assert!(config().is_err());
    let cert = Command::new("openssl")
        .current_dir(&dir)
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
            "privkey.pem",
            "-out",
            "fullchain.pem",
        ])
        .output()
        .unwrap();
    assert!(cert.status.success(), "{}", String::from_utf8_lossy(&cert.stderr));
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(dir.join("fullchain.pem")).unwrap()).unwrap();
    let client =
        Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());
    let auth = config().unwrap();
    fs::remove_file(dir.join("privkey.pem")).unwrap();
    assert!(config().is_err());
    fs::remove_file(dir.join("fullchain.pem")).unwrap();
    fs::remove_dir(dir).unwrap();

    let mut view =
        RemoteView::bind_secured(&["127.0.0.1:0"], Default::default(), Some(auth)).unwrap();
    let addr = view.addr();
    let host = format!("localhost:{}", addr.port());
    let origin = format!("Origin: https://{host}\r\n");
    let plain = format!("POST /login HTTP/1.1\r\nHost: {host}\r\n\r\n");
    assert!(request(addr, &plain).0.contains("403"));
    let send = |line: &str, headers: &str, body: &str, status: u16| {
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let conn = ClientConnection::new(client.clone(), "localhost".try_into().unwrap()).unwrap();
        let mut stream = StreamOwned::new(conn, tcp);
        write!(
            stream,
            "{line} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert!(first.starts_with(&format!("HTTP/1.1 {status} ")), "{line}: {first}");
        reader
    };
    send("GET /sudo/events", "", "", 401);
    let mut login = send("POST /login", &origin, "pin=654321", 200);
    let cookie = login
        .by_ref()
        .lines()
        .map(Result::unwrap)
        .take_while(|s| !s.is_empty())
        .find(|s| s.starts_with("Set-Cookie: __Host-cz_kvm="))
        .unwrap();
    assert!(
        cookie.contains("; Secure")
            && cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
    );
    let session = format!("Cookie: {}\r\n", cookie[12..].split(';').next().unwrap());
    let mut events = send("GET /sudo/events", &session, "", 200).lines();
    let mut next =
        || events.by_ref().map(Result::unwrap).find(|s| s.starts_with("data: ")).unwrap();
    assert_eq!(next(), "data: null");
    let ticket = view.offer_approval(Action::Reboot, false).unwrap();
    let id_of = |event: String| {
        event.split("\"id\":\"").nth(1).unwrap().split('"').next().unwrap().to_string()
    };
    let id = id_of(next());
    let header = format!("{session}X-CZ-Request: {id}\r\n");
    let valid = format!("{origin}{header}");
    send("POST /sudo/answer", &header, "test", 403);
    send("POST /sudo/answer", &format!("Origin: https://other.invalid\r\n{header}"), "test", 403);
    send("POST /sudo/answer", &valid, "two\nlines", 400);
    assert!(ticket.take().is_none());
    send("POST /sudo/answer", &valid, "test", 204);
    assert!(matches!(ticket.take(),Some(Answer::Password(p)) if p.as_str()=="test"));
    assert!(view.poll_raw().is_none() && view.poll().is_none());
    assert_eq!(next(), "data: null");
    let retry = view.offer_approval(Action::Reboot, true).unwrap();
    let event = next();
    assert!(event.contains("\"retry\":true"));
    let new_id = id_of(event);
    assert_ne!(id, new_id);
    send("POST /sudo/answer", &valid, "test", 409);
    send("POST /sudo/cancel", &valid.replace(&id, &new_id), "", 204);
    assert!(matches!(retry.take(), Some(Answer::Cancel)));
    assert_eq!(next(), "data: null");
    let expired = view.offer_approval(Action::Shutdown, false).unwrap();
    let old = id_of(next());
    drop(expired);
    send("POST /sudo/answer", &valid.replace(&id, &old), "test", 409);

    // A certificate or mode change must disconnect even an idle stream.
    assert_eq!(next(), "data: null");
    drop(view);
    assert_eq!(events.next().unwrap().unwrap(), "");
    match events.next() {
        None => {}
        Some(Err(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ) => {}
        other => panic!("stale approval stream: {other:?}"),
    }
}

#[test]
fn tunnel_dropzone_imports_ephemeral_profiles_and_honours_pin_auth() {
    use flipper_ui::remote::AuthConfig;
    use rustls::{
        pki_types::{pem::PemObject, CertificateDer},
        ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::sync::Arc;

    let td = std::env::temp_dir().join(format!("cz-kvm-tunnel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&td);
    let run_dir = td.join("run");
    let cert_dir = td.join("cert");
    std::fs::create_dir_all(&cert_dir).unwrap();

    let cz_tunnel = td.join("cz-tunnel");
    let calls = td.join("calls");
    std::fs::write(
        &cz_tunnel,
        format!(
            r#"#!/bin/sh
echo "$*" >> '{calls}'
case "$1" in
import) cat >> '{calls}'; echo '{{"ok": true, "name": "kvm-vless", "engine": "sing-box"}}' ;;
list-profiles) echo '[{{"name": "kvm-vless", "engine": "sing-box", "storage": "ephemeral", "uuid": "b831381d"}}]' ;;
esac
"#,
            calls = calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cz_tunnel, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::env::set_var("CZ_TUNNEL_BIN", &cz_tunnel);
    std::env::set_var("CZ_TUNNEL_RUN_DIR", &run_dir);

    // 1. Plaintext HTTP Web KVM MUST reject /tunnel/import even after PIN login.
    let http_view = RemoteView::bind_secured(
        &["127.0.0.1:0"],
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/remote"),
        Some(AuthConfig::new("246810".into(), true)),
    )
    .expect("bind http secured");
    let http_addr = http_view.addr();
    let http_host = format!("127.0.0.1:{}", http_addr.port());
    let login_body = "{\"pin\":\"246810\"}";
    let mut http_login = TcpStream::connect(http_addr).expect("connect http login");
    write!(
        http_login,
        "POST /login HTTP/1.1\r\nHost: {http_host}\r\nOrigin: http://{http_host}\r\nContent-Length: {}\r\n\r\n{login_body}",
        login_body.len()
    )
    .expect("write http login");
    let mut http_login_reader = BufReader::new(http_login);
    let mut http_cookie = String::new();
    loop {
        let mut h = String::new();
        http_login_reader.read_line(&mut h).expect("hdr");
        let ht = h.trim_end();
        if ht.is_empty() {
            break;
        }
        if let Some((_, v)) =
            ht.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        {
            http_cookie = format!("Cookie: {}\r\n", v.split(';').next().unwrap_or("").trim());
        }
    }
    assert!(http_cookie.contains("cz_kvm="));
    let plain_imp_body =
        "{\"payload\":\"socks5://10.55.0.2:1080\",\"name\":\"plain\",\"storage\":\"ephemeral\"}";
    let (plain_imp_st, plain_imp_bytes) = request(
        http_addr,
        &format!(
            "POST /tunnel/import HTTP/1.1\r\nHost: {http_host}\r\n{http_cookie}Origin: http://{http_host}\r\nContent-Length: {}\r\n\r\n{plain_imp_body}",
            plain_imp_body.len()
        ),
    );
    assert!(plain_imp_st.contains("403"), "HTTP import must be forbidden: {plain_imp_st}");
    assert!(
        String::from_utf8_lossy(&plain_imp_bytes).contains("HTTPS login required"),
        "expected HTTPS requirement message"
    );
    drop(http_view);

    // 2. HTTPS Web KVM with PIN authentication allows validated 0600 profile uploads.
    let cert_out = Command::new("openssl")
        .current_dir(&cert_dir)
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
            "privkey.pem",
            "-out",
            "fullchain.pem",
        ])
        .output()
        .expect("openssl cert");
    assert!(cert_out.status.success(), "{}", String::from_utf8_lossy(&cert_out.stderr));

    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(cert_dir.join("fullchain.pem")).unwrap()).unwrap();
    let tls_client =
        Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());
    let tls_auth = AuthConfig::new("246810".into(), true).with_tls(&cert_dir).expect("tls auth");

    let view = RemoteView::bind_secured(
        &["127.0.0.1:0"],
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/remote"),
        Some(tls_auth),
    )
    .expect("bind https secured");
    let addr = view.addr();
    let host = format!("localhost:{}", addr.port());

    let https_req = |req_line: &str,
                     extra_headers: &str,
                     body: &str|
     -> (String, String, Vec<u8>) {
        let tcp = TcpStream::connect(addr).expect("connect tls");
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn =
            ClientConnection::new(tls_client.clone(), "localhost".try_into().unwrap()).unwrap();
        let mut stream = StreamOwned::new(conn, tcp);
        write!(
            stream,
            "{req_line} HTTP/1.1\r\nHost: {host}\r\n{extra_headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .expect("tls write");
        let mut reader = BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status).expect("tls status");
        let mut set_cookie = String::new();
        let mut content_len = 0usize;
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).expect("tls hdr");
            let ht = h.trim_end();
            if ht.is_empty() {
                break;
            }
            if let Some((k, v)) = ht.split_once(':') {
                let v = v.trim();
                if k.eq_ignore_ascii_case("set-cookie") {
                    set_cookie = v.split(';').next().unwrap_or("").trim().to_string();
                } else if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.parse().unwrap_or(0);
                }
            }
        }
        let mut resp_body = vec![0; content_len];
        if content_len > 0 {
            reader.read_exact(&mut resp_body).expect("tls body");
        }
        (status, set_cookie, resp_body)
    };

    let (pac_st, pac) = request(addr, &format!("GET /proxy.pac HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    assert!(pac_st.contains("200"), "{pac_st}");
    assert!(String::from_utf8_lossy(&pac).contains("FindProxyForURL"));
    for req in ["GET /", "GET /proxy/status", "POST /proxy.pac", "POST /login"] {
        let (st, _) =
            request(addr, &format!("{req} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n"));
        assert!(st.contains("403"), "{req}: {st}");
    }

    // Unauthenticated callers cannot read tunnel status or import profiles over HTTPS either.
    let (unauth_st, _, _) = https_req("GET /tunnel/status", "", "");
    assert!(unauth_st.contains("401"), "unauthenticated status: {unauth_st}");
    let (unauth_imp, _, _) =
        https_req("POST /tunnel/import", &format!("Origin: https://{host}\r\n"), "{}");
    assert!(unauth_imp.contains("401"), "unauthenticated import: {unauth_imp}");

    // Authenticate with PIN over HTTPS to obtain `__Host-cz_kvm` Secure session cookie.
    let (login_status, session_kv, _) =
        https_req("POST /login", &format!("Origin: https://{host}\r\n"), login_body);
    assert!(login_status.contains("200"), "{login_status}");
    assert!(session_kv.starts_with("__Host-cz_kvm="), "expected __Host- cookie, got {session_kv}");
    let cookie = format!("Cookie: {session_kv}\r\n");
    let valid_hdrs = format!("{cookie}Origin: https://{host}\r\n");

    // Authenticated page & shared JS expose the dropzone button and HTTPS transport guard.
    let (_, _, page_bytes) = https_req("GET /", &cookie, "");
    let page = String::from_utf8_lossy(&page_bytes);
    assert!(page.contains("flipperTunnelDropzone") && page.contains("modalOpen()"));
    let (_, _, js_bytes) = https_req("GET /remote.js", &cookie, "");
    let js = String::from_utf8_lossy(&js_bytes);
    assert!(js.contains("tunnel/import") && js.contains("cz-tunnel-dlg"));

    // Cross-origin POST is rejected by CSRF check even with a valid session cookie.
    let (csrf_st, _, _) = https_req(
        "POST /tunnel/import",
        &format!("{cookie}Origin: https://evil.invalid\r\n"),
        "{}",
    );
    assert!(csrf_st.contains("403"), "cross-origin import: {csrf_st}");

    let vless_body = "{\"payload\":\"vless://b831381d-6324-4d53-ad4f-8cda98b3f811@kvm.example.com:443?security=tls&sni=kvm.example.com#kvm-vless\",\"name\":\"\",\"storage\":\"ephemeral\"}";
    let (imp_st, _, imp_bytes) = https_req("POST /tunnel/import", &valid_hdrs, vless_body);
    assert!(imp_st.contains("200"), "import status: {imp_st}");
    let imp_txt = String::from_utf8_lossy(&imp_bytes);
    assert!(imp_txt.contains("\"ok\": true") || imp_txt.contains("\"ok\":true"), "{imp_txt}");
    assert!(imp_txt.contains("\"engine\": \"sing-box\""), "{imp_txt}");

    // The payload has a password. It goes through a pipe, because every user can read arguments.
    let vless = "vless://b831381d-6324-4d53-ad4f-8cda98b3f811@kvm.example.com:443?security=tls&sni=kvm.example.com#kvm-vless";
    let want = format!("import --from stdin --storage ephemeral --json\n{vless}");
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), want);

    // Path-traversal profile name is rejected cleanly.
    let bad_body = "{\"payload\":\"socks5://10.55.0.2:1080\",\"name\":\"../escape\",\"storage\":\"ephemeral\"}";
    let (_, _, bad_bytes) = https_req("POST /tunnel/import", &valid_hdrs, bad_body);
    let bad_txt = String::from_utf8_lossy(&bad_bytes);
    assert!(bad_txt.contains("\"ok\":false"), "{bad_txt}");
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), want);

    // GET /tunnel/status lists the profile without its other fields.
    let (st_hdr, _, st_bytes) = https_req("GET /tunnel/status", &cookie, "");
    assert!(st_hdr.contains("200"));
    let st_txt = String::from_utf8_lossy(&st_bytes);
    assert!(st_txt.contains("\"kvm-vless\""), "{st_txt}");
    assert!(!st_txt.contains("b831381d"), "UUID leaked in /tunnel/status: {st_txt}");

    std::env::remove_var("CZ_TUNNEL_BIN");
    std::env::remove_var("CZ_TUNNEL_RUN_DIR");
    let _ = std::fs::remove_dir_all(&td);
}

#[test]
fn desktop_never_serves_the_native_vnc_password() {
    let view = view();
    let (status, body) = request(view.addr(), "GET /desktop HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(status.contains("200"));
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("new RFB("));
    assert!(!page.contains("vnc/login"));
    let (status, _) = request(view.addr(), "GET /vnc/login HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(status.contains("404"), "{status}");
}

#[test]
fn serves_licensed_xterm_scripts_and_handles_missing_assets_cleanly() {
    let view = view();
    for path in ["/terminal/xterm.js", "/terminal/addon-fit.js"] {
        let (st, body) = request(view.addr(), &format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert!(st.contains("200"), "{path}: {st}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with("/* ") && text.contains("MIT"), "{path} missing license header");
    }
    let (novnc_st, novnc_body) =
        request(view.addr(), "GET /novnc-1.6.0/core/rfb.js HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(novnc_st.contains("200") && !novnc_body.is_empty(), "{novnc_st}");

    let empty = std::env::temp_dir().join(format!("cz-missing-kvm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&empty);
    std::fs::create_dir_all(&empty).unwrap();
    let missing_view = RemoteView::bind("127.0.0.1:0", empty.clone()).expect("bind empty assets");
    for page in ["/", "/apps", "/desktop", "/terminal"] {
        let (st, _) =
            request(missing_view.addr(), &format!("GET {page} HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert!(st.contains("503"), "{page} should 503 when asset is missing: {st}");
    }
    for sub in [
        "/remote.js",
        "/terminal/xterm.js",
        "/terminal/addon-fit.js",
        "/terminal/xterm.css",
        "/novnc-1.6.0/core/rfb.js",
    ] {
        let (st, _) =
            request(missing_view.addr(), &format!("GET {sub} HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert!(st.contains("404"), "{sub} should 404 when asset is missing: {st}");
    }
    drop(missing_view);
    let _ = std::fs::remove_dir_all(&empty);
}

fn request_with_headers(addr: std::net::SocketAddr, req: &str) -> (String, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(req.as_bytes()).expect("write");
    let mut reader = BufReader::new(stream);

    let mut status = String::new();
    reader.read_line(&mut status).expect("status line");
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("header");
        if line.trim_end().is_empty() {
            break;
        }
        headers.push_str(&line);
    }
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("body");
    (status, headers, body)
}

#[test]
fn proxy_pivot_pac_and_net_interfaces_enforce_security_and_serve_controls() {
    use flipper_ui::remote::AuthConfig;

    let view = RemoteView::bind_secured(
        &["127.0.0.1:0"],
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/remote"),
        Some(AuthConfig::new("135790".into(), true)),
    )
    .expect("bind secured");
    let addr = view.addr();
    let host = format!("127.0.0.1:{}", addr.port());

    // A PAC fetcher sends no cookie.
    let (pac_status, pac_headers, pac_body) =
        request_with_headers(addr, &format!("GET /proxy.pac HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    assert!(pac_status.contains("200"), "pac status: {pac_status}");
    assert!(
        pac_headers
            .to_ascii_lowercase()
            .contains("content-type: application/x-ns-proxy-autoconfig"),
        "pac headers: {pac_headers}"
    );
    let pac_text = String::from_utf8_lossy(&pac_body);
    assert!(pac_text.contains("FindProxyForURL(url, host)"));
    assert!(pac_text.contains("\"localhost\""));
    assert!(pac_text.contains("\"127.0.0.1\""));
    assert!(pac_text.contains("\"10.55.0.1\""));
    assert!(pac_text.contains("return \"DIRECT\";"));

    let (st_unauth, _) =
        request(addr, &format!("GET /proxy/status HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    assert!(st_unauth.contains("401"), "unauth /proxy/status must 401: {st_unauth}");
    let (if_unauth, _) =
        request(addr, &format!("GET /net/interfaces HTTP/1.1\r\nHost: {host}\r\n\r\n"));
    assert!(if_unauth.contains("401"), "unauth /net/interfaces must 401: {if_unauth}");

    let login_body = "{\"pin\":\"135790\"}";
    let (login_st, login_hdrs, _) = request_with_headers(
        addr,
        &format!(
            "POST /login HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Length: {}\r\n\r\n{login_body}",
            login_body.len()
        ),
    );
    assert!(login_st.contains("200"), "login: {login_st}");
    let cookie = login_hdrs
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("set-cookie")
                .then(|| v.split(';').next().unwrap_or("").trim().to_string())
        })
        .expect("session cookie");

    let (ps_st, ps_body) = request(
        addr,
        &format!("GET /proxy/status HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\n\r\n"),
    );
    assert!(ps_st.contains("200"), "{ps_st}");
    let ps_json: serde_json::Value = serde_json::from_slice(&ps_body).expect("proxy status json");
    assert_eq!(ps_json["bind"], "10.55.0.1");
    assert_eq!(ps_json["port"], 1080);
    assert_eq!(ps_json["endpoint"], "10.55.0.1:1080");
    assert_eq!(ps_json["pac_url"], "http://10.55.0.1:8899/proxy.pac");
    assert_eq!(ps_json["running"], false);

    let toggle_body = "{\"enabled\":true,\"bind\":\"0.0.0.0\"}";
    let (csrf_st, _) = request(
        addr,
        &format!(
            "POST /proxy/toggle HTTP/1.1\r\nHost: {host}\r\nOrigin: http://evil.invalid\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{toggle_body}",
            toggle_body.len()
        ),
    );
    assert!(csrf_st.contains("403"), "cross-origin toggle must 403: {csrf_st}");

    let (tog_st, tog_body) = request(
        addr,
        &format!(
            "POST /proxy/toggle HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{toggle_body}",
            toggle_body.len()
        ),
    );
    assert!(tog_st.contains("200"), "{tog_st}");
    let tog_json: serde_json::Value = serde_json::from_slice(&tog_body).expect("toggle json");
    assert_eq!(tog_json["bind"], "10.55.0.1");
    if tog_json["ok"] == false {
        assert!(!tog_json["error"].as_str().unwrap_or("").is_empty());
    }

    let (if_st, if_body) = request(
        addr,
        &format!("GET /net/interfaces HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\n\r\n"),
    );
    assert!(if_st.contains("200"), "{if_st}");
    let if_json: serde_json::Value = serde_json::from_slice(&if_body).expect("interfaces json");
    let ifaces = if_json["interfaces"].as_array().expect("interfaces array");
    assert!(ifaces.iter().any(|i| i["name"] == "lo" && i["group"] == "local"));
    for item in ifaces {
        let name = item["name"].as_str().unwrap_or("");
        assert!(!name.is_empty() && !name.starts_with('-'));
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')));
    }

    let (apps_st, apps_body) =
        request(addr, &format!("GET /apps HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\n\r\n"));
    assert!(apps_st.contains("200"), "{apps_st}");
    let html = String::from_utf8_lossy(&apps_body);
    assert!(html.contains("[Proxy Pivot]"));
    assert!(html.contains("10.55.0.1:1080"));
    assert!(html.contains("http://10.55.0.1:8899/proxy.pac"));
    assert!(html.contains("refresh-interfaces"));
    assert!(html.contains("net/interfaces"));
}
