//! RX-only auto-baud UART monitor, and the handoff to `tio`.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::arb::{self, PinLockReason};

pub const BAUDS: [u32; 5] = [115_200, 57_600, 38_400, 19_200, 9_600];
const DWELL_MS: u64 = 240;
const RX_RING_CAP: usize = 4096;
const MIN_LOCK_BYTES: usize = 16;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BaudScore {
    pub total: usize,
    pub printable_ratio: f32,
    pub clean_ratio: f32,
    pub bad_ratio: f32,
    pub line_breaks: usize,
    pub framed_lines: usize,
    pub score: u8,
    pub confident: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UartEvent {
    TestingBaud {
        dev: String,
        baud: u32,
        score: Option<u8>,
        rx_bytes: usize,
    },
    Locked {
        dev: String,
        baud: u32,
        score: u8,
        preview: Vec<String>,
        rx_bytes: usize,
    },
    LiveRx {
        dev: String,
        baud: u32,
        preview: Vec<String>,
        rx_bytes: usize,
    },
    Blocked {
        dev: String,
        reason: PinLockReason,
    },
    Error {
        dev: String,
        message: String,
    },
}

/// The index after the CSI sequence (`\x1b[...<final>`) at `i`, if there is one.
fn skip_ansi_csi(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 2 >= bytes.len() || bytes[i] != 0x1b || bytes[i + 1] != b'[' {
        return None;
    }
    let mut j = i + 2;
    let limit = (j + 16).min(bytes.len());
    while j < limit {
        let b = bytes[j];
        if (0x40..=0x7e).contains(&b) {
            return Some(j + 1);
        }
        if !(0x30..=0x3f).contains(&b) {
            return None;
        }
        j += 1;
    }
    None
}

/// The same for an OSC sequence (`\x1b]...(\x07|\x1b\\)`).
fn skip_ansi_osc(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 2 >= bytes.len() || bytes[i] != 0x1b || bytes[i + 1] != b']' {
        return None;
    }
    let mut j = i + 2;
    let limit = (j + 128).min(bytes.len());
    while j < limit {
        if bytes[j] == 0x07 {
            return Some(j + 1);
        }
        if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
            return Some(j + 2);
        }
        j += 1;
    }
    None
}

pub fn score_baud_sample(bytes: &[u8]) -> BaudScore {
    if bytes.is_empty() {
        return BaudScore {
            total: 0,
            printable_ratio: 0.0,
            clean_ratio: 0.0,
            bad_ratio: 0.0,
            line_breaks: 0,
            framed_lines: 0,
            score: 0,
            confident: false,
        };
    }

    let mut printable = 0usize;
    let mut line_ws = 0usize;
    let mut framing_bad = 0usize;
    let mut high_bit = 0usize;
    let mut ctrl_bad = 0usize;
    let mut alnum = 0usize;
    let mut line_breaks = 0usize;
    let mut framed_lines = 0usize;
    let mut seg_printable = 0usize;
    let mut seg_bad = 0usize;
    let mut counts = [0usize; 96];
    let mut counted_bytes = 0usize;

    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_ansi_csi(bytes, i).or_else(|| skip_ansi_osc(bytes, i)) {
            i = next;
            continue;
        }
        let b = bytes[i];
        i += 1;
        counted_bytes += 1;
        match b {
            0x20..=0x7e => {
                printable += 1;
                seg_printable += 1;
                if b.is_ascii_alphanumeric() {
                    alnum += 1;
                }
                counts[(b - 0x20) as usize] += 1;
            }
            b'\n' => {
                line_ws += 1;
                line_breaks += 1;
                if seg_printable >= 3 && seg_bad == 0 {
                    framed_lines += 1;
                }
                seg_printable = 0;
                seg_bad = 0;
            }
            b'\r' => {
                line_ws += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    // CRLF counts as one break, on the '\n'.
                } else {
                    line_breaks += 1;
                    if seg_printable >= 3 && seg_bad == 0 {
                        framed_lines += 1;
                    }
                    seg_printable = 0;
                    seg_bad = 0;
                }
            }
            b'\t' => {
                line_ws += 1;
            }
            0x00 | 0xff => {
                framing_bad += 1;
                seg_bad += 1;
            }
            0x80..=0xfe => {
                high_bit += 1;
                seg_bad += 1;
            }
            _ => {
                ctrl_bad += 1;
                seg_bad += 1;
            }
        }
    }

    if counted_bytes == 0 {
        return BaudScore {
            total: bytes.len(),
            printable_ratio: 0.0,
            clean_ratio: 0.0,
            bad_ratio: 0.0,
            line_breaks: 0,
            framed_lines: 0,
            score: 0,
            confident: false,
        };
    }

    let total_f = counted_bytes as f32;
    let printable_ratio = printable as f32 / total_f;
    let clean_ratio = (printable + line_ws) as f32 / total_f;
    let bad_ratio = (framing_bad + high_bit + ctrl_bad) as f32 / total_f;
    let unique_printable = counts.iter().filter(|&&c| c > 0).count();
    let max_char_share = if printable > 0 {
        *counts.iter().max().unwrap_or(&0) as f32 / printable as f32
    } else {
        1.0
    };

    let mut raw_score = clean_ratio * 55.0 + printable_ratio * 15.0;
    if framed_lines >= 1 {
        raw_score += 15.0;
    }
    if framed_lines >= 2 {
        raw_score += 5.0;
    }
    if printable > 0 && (alnum as f32 / printable as f32) >= 0.40 {
        raw_score += 10.0;
    }
    raw_score -= bad_ratio * 140.0;
    if max_char_share >= 0.80 || unique_printable < 4 {
        raw_score -= 45.0;
    }
    let score = raw_score.clamp(0.0, 100.0).round() as u8;

    let confident = counted_bytes >= MIN_LOCK_BYTES
        && clean_ratio >= 0.88
        && printable_ratio >= 0.55
        && bad_ratio <= 0.08
        && unique_printable >= 4
        && max_char_share < 0.80
        && score >= 75
        && (framed_lines >= 1 || printable >= 24);

    BaudScore {
        total: bytes.len(),
        printable_ratio,
        clean_ratio,
        bad_ratio,
        line_breaks,
        framed_lines,
        score,
        confident,
    }
}

pub fn pick_best_baud(windows: &[(u32, &[u8])]) -> Option<(u32, BaudScore)> {
    let mut scored: Vec<(u32, BaudScore)> = windows
        .iter()
        .map(|&(baud, data)| (baud, score_baud_sample(data)))
        .collect();
    scored.sort_by_key(|(_, s)| std::cmp::Reverse(s.score));
    let (best_baud, best) = scored.first()?.clone();
    if best.confident {
        return Some((best_baud, best));
    }
    let runner_up = scored.get(1).map(|(_, s)| s.score).unwrap_or(0);
    if best.total >= MIN_LOCK_BYTES && best.score >= 70 && best.score >= runner_up.saturating_add(15) {
        return Some((best_baud, best));
    }
    None
}

/// The last `max_lines` lines with text, without escapes and control bytes.
pub fn sanitize_rx_lines(bytes: &[u8], max_lines: usize) -> Vec<String> {
    if max_lines == 0 || bytes.is_empty() {
        return Vec::new();
    }
    let mut cleaned = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_ansi_csi(bytes, i).or_else(|| skip_ansi_osc(bytes, i)) {
            i = next;
            continue;
        }
        let b = bytes[i];
        i += 1;
        match b {
            0x20..=0x7e => cleaned.push(b as char),
            b'\t' => cleaned.push(' '),
            b'\n' => cleaned.push('\n'),
            b'\r' => {
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                }
                cleaned.push('\n');
            }
            _ => cleaned.push('.'),
        }
    }
    let mut lines: Vec<String> = cleaned
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim_start().to_string())
        .collect();
    if lines.len() > max_lines {
        let start = lines.len() - max_lines;
        lines.drain(..start);
    }
    lines
}

fn baud_to_speed(baud: u32) -> Option<libc::speed_t> {
    match baud {
        9_600 => Some(libc::B9600),
        19_200 => Some(libc::B19200),
        38_400 => Some(libc::B38400),
        57_600 => Some(libc::B57600),
        115_200 => Some(libc::B115200),
        _ => None,
    }
}

fn configure_rx_only_termios(fd: libc::c_int, baud: u32) -> io::Result<()> {
    let Some(speed) = baud_to_speed(baud) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported baud rate"));
    };
    // SAFETY: `termios` is initialized by `tcgetattr` on a valid open tty fd.
    unsafe {
        let mut tio: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut tio) != 0 {
            return Err(io::Error::last_os_error());
        }
        libc::cfmakeraw(&mut tio);
        tio.c_cflag |= libc::CLOCAL | libc::CREAD | libc::CS8;
        tio.c_cflag &= !(libc::PARENB | libc::CSTOPB | libc::CRTSCTS);
        tio.c_iflag &= !(libc::IXON | libc::IXOFF | libc::IXANY);
        tio.c_lflag &= !(libc::ECHO | libc::ECHOE | libc::ECHOK | libc::ECHONL | libc::ICANON | libc::ISIG);
        tio.c_cc[libc::VMIN] = 0;
        tio.c_cc[libc::VTIME] = 0;
        if libc::cfsetispeed(&mut tio, speed) != 0 || libc::cfsetospeed(&mut tio, speed) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::tcsetattr(fd, libc::TCSANOW, &tio) != 0 {
            return Err(io::Error::last_os_error());
        }
        // Input only: this port must never send.
        let _ = libc::tcflush(fd, libc::TCIFLUSH);
    }
    Ok(())
}

fn make_wake_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` points to a 2-element stack array; flags prevent fd leaks.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` returned two newly allocated valid fds.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

/// `close_now()` and drop return only after the tty is closed.
pub struct UartSession {
    stop: Arc<AtomicBool>,
    wake_write: Option<OwnedFd>,
    join: Option<JoinHandle<()>>,
    closed: Arc<AtomicBool>,
}

impl UartSession {
    /// Finds the baud rate, unless `fixed_baud` sets it.
    pub fn start(
        dev: String,
        fixed_baud: Option<u32>,
        emit: impl Fn(UartEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let (wake_read, wake_write) = make_wake_pipe()?;

        let use_fixture = std::env::var("CZ_PROBE_UART_FIXTURE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            || (cz_runner::fixture_mode() && !dev.starts_with("/dev/pts/"));

        let stop_bg = stop.clone();
        let closed_bg = closed.clone();
        let join = thread::Builder::new()
            .name("cz-probe-uart".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                if use_fixture {
                    run_fixture_worker(dev, fixed_baud, stop_bg, wake_read, emit);
                } else {
                    run_live_worker(dev, fixed_baud, stop_bg, wake_read, emit);
                }
                closed_bg.store(true, Ordering::Release);
            })?;

        Ok(Self {
            stop,
            wake_write: Some(wake_write),
            join: Some(join),
            closed,
        })
    }

    pub fn is_fd_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn close_now(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake_write.take();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for UartSession {
    fn drop(&mut self) {
        self.close_now();
    }
}

fn run_fixture_worker(
    dev: String,
    fixed_baud: Option<u32>,
    stop: Arc<AtomicBool>,
    _wake_read: OwnedFd,
    emit: impl Fn(UartEvent),
) {
    if let Err(reason) = arb::check_uart_node_arbitration(Path::new(&dev), false) {
        emit(UartEvent::Blocked { dev, reason });
        return;
    }
    let baud = fixed_baud.unwrap_or(115_200);
    emit(UartEvent::TestingBaud { dev: dev.clone(), baud, score: None, rx_bytes: 0 });
    thread::sleep(Duration::from_millis(30));
    if stop.load(Ordering::Acquire) {
        return;
    }
    let sample = b"U-Boot 2025.01 (CardputerZero target)\r\nStarting kernel ...\r\nOpenWrt login: \r\n";
    let sc = score_baud_sample(sample);
    let preview = sanitize_rx_lines(sample, 3);
    emit(UartEvent::Locked {
        dev,
        baud,
        score: sc.score,
        preview,
        rx_bytes: sample.len(),
    });
    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(20));
    }
}

fn run_live_worker(
    dev: String,
    fixed_baud: Option<u32>,
    stop: Arc<AtomicBool>,
    wake_read: OwnedFd,
    emit: impl Fn(UartEvent),
) {
    if let Err(reason) = arb::check_uart_node_arbitration(Path::new(&dev), true) {
        emit(UartEvent::Blocked { dev, reason });
        return;
    }

    // Read-only, so the kernel itself refuses to send.
    let mut file = match OpenOptions::new()
        .read(true)
        .write(false)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(&dev)
    {
        Ok(f) => f,
        Err(e) => {
            emit(UartEvent::Error {
                dev,
                message: format!("open failed: {e}"),
            });
            return;
        }
    };

    let fd = file.as_raw_fd();
    // SAFETY: `flock` operates on our valid open tty descriptor.
    let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            drop(file);
            emit(UartEvent::Blocked {
                dev,
                reason: PinLockReason::ProcessBusy("exclusive tty flock".into()),
            });
            return;
        }
    }

    let mut baud_idx = 0usize;
    let mut locked_baud = fixed_baud;
    let mut current_baud = fixed_baud.unwrap_or(BAUDS[0]);
    if let Err(e) = configure_rx_only_termios(fd, current_baud) {
        emit(UartEvent::Error {
            dev,
            message: format!("termios failed: {e}"),
        });
        return;
    }

    let mut window: Vec<u8> = Vec::with_capacity(1024);
    let mut live_ring: Vec<u8> = Vec::with_capacity(RX_RING_CAP);
    let mut chunk = [0u8; 256];
    let mut total_rx = 0usize;
    let mut dwell_start = Instant::now();
    let mut last_emit = Instant::now();
    let mut last_arb_check = Instant::now();
    let wake_fd = wake_read.as_raw_fd();

    if let Some(baud) = locked_baud {
        emit(UartEvent::Locked {
            dev: dev.clone(),
            baud,
            score: 100,
            preview: Vec::new(),
            rx_bytes: 0,
        });
    } else {
        emit(UartEvent::TestingBaud {
            dev: dev.clone(),
            baud: current_baud,
            score: None,
            rx_bytes: 0,
        });
    }

    while !stop.load(Ordering::Acquire) {
        // A Cap app that takes cz-cap.lock gets ttyS0 at once.
        if dev.ends_with("/ttyS0") && last_arb_check.elapsed() >= Duration::from_millis(500) {
            last_arb_check = Instant::now();
            if let Err(reason) = arb::check_uart_node_arbitration(Path::new(&dev), false) {
                drop(file);
                emit(UartEvent::Blocked { dev, reason });
                return;
            }
        }

        let mut pfds = [
            libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `pfds` points to 2 valid stack structs.
        let prc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 40) };
        if stop.load(Ordering::Acquire) || (pfds[1].revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
            break;
        }

        if prc > 0 && (pfds[0].revents & libc::POLLIN) != 0 {
            match file.read(&mut chunk) {
                Ok(0) => {
                    // Peer closed or PTY detached.
                    if locked_baud.is_none() {
                        break;
                    }
                }
                Ok(n) => {
                    total_rx += n;
                    let slice = &chunk[..n];
                    if locked_baud.is_some() {
                        live_ring.extend_from_slice(slice);
                        if live_ring.len() > RX_RING_CAP {
                            let drop_n = live_ring.len() - RX_RING_CAP;
                            live_ring.drain(..drop_n);
                        }
                        if last_emit.elapsed() >= Duration::from_millis(120) {
                            last_emit = Instant::now();
                            let preview = sanitize_rx_lines(&live_ring, 8);
                            emit(UartEvent::LiveRx {
                                dev: dev.clone(),
                                baud: current_baud,
                                preview,
                                rx_bytes: total_rx,
                            });
                        }
                    } else {
                        window.extend_from_slice(slice);
                        if window.len() > 2048 {
                            let drop_n = window.len() - 2048;
                            window.drain(..drop_n);
                        }
                        let sc = score_baud_sample(&window);
                        if sc.confident {
                            locked_baud = Some(current_baud);
                            live_ring.extend_from_slice(&window);
                            let preview = sanitize_rx_lines(&live_ring, 8);
                            emit(UartEvent::Locked {
                                dev: dev.clone(),
                                baud: current_baud,
                                score: sc.score,
                                preview,
                                rx_bytes: total_rx,
                            });
                            window.clear();
                            last_emit = Instant::now();
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    emit(UartEvent::Error {
                        dev,
                        message: format!("read failed: {e}"),
                    });
                    return;
                }
            }
        }

        if locked_baud.is_none() && dwell_start.elapsed() >= Duration::from_millis(DWELL_MS) {
            let last_score = (!window.is_empty()).then(|| score_baud_sample(&window).score);
            window.clear();
            baud_idx = (baud_idx + 1) % BAUDS.len();
            current_baud = BAUDS[baud_idx];
            if let Err(e) = configure_rx_only_termios(fd, current_baud) {
                emit(UartEvent::Error {
                    dev,
                    message: format!("termios failed: {e}"),
                });
                return;
            }
            dwell_start = Instant::now();
            emit(UartEvent::TestingBaud {
                dev: dev.clone(),
                baud: current_baud,
                score: last_score,
                rx_bytes: total_rx,
            });
        }
    }

    // SAFETY: `fd` is open until the drop below.
    unsafe {
        let _ = libc::flock(fd, libc::LOCK_UN);
    }
    drop(file);
}

fn find_executable(env_override: &str, candidates: &[&str], name: &str) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_override) {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "none" {
            return None;
        }
        let p = PathBuf::from(trimmed);
        return p.is_file().then_some(p);
    }
    for cand in candidates {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub const TIO_BAUDS: [u32; 11] = [
    1_200, 2_400, 4_800, 9_600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600,
];

pub fn is_valid_tio_baud(baud: u32) -> bool {
    TIO_BAUDS.contains(&baud)
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg.as_bytes()[0].is_ascii_alphanumeric()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn is_safe_dev_path(dev: &str) -> bool {
    if dev.len() > 128 || dev.ends_with('/') {
        return false;
    }
    let Some(rel) = dev.strip_prefix("/dev/") else {
        return false;
    };
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.is_empty() || !parts.iter().all(|s| is_safe_segment(s)) {
        return false;
    }
    match parts.as_slice() {
        [node] => {
            for prefix in ["ttyUSB", "ttyACM", "ttyS", "ttyAMA"] {
                if let Some(num) = node.strip_prefix(prefix) {
                    return !num.is_empty() && num.len() <= 4 && num.bytes().all(|b| b.is_ascii_digit());
                }
            }
            false
        }
        ["pts", num] => !num.is_empty() && num.len() <= 6 && num.bytes().all(|b| b.is_ascii_digit()),
        ["serial", "by-id" | "by-path", name] => is_safe_segment(name),
        _ => false,
    }
}

fn is_safe_exec_path(path: &Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    path.is_absolute()
        && !s.is_empty()
        && s.len() <= 256
        && !s.bytes().any(|b| b.is_ascii_control() || matches!(b, b'"' | b'\'' | b'\\'))
}

fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// The `.fap.sh` that czctl opens to show `tio` in cz-term.
pub fn build_tio_launcher_script(term_bin: &Path, tio_bin: &Path, baud: u32, dev: &str) -> String {
    let term_s = term_bin.display().to_string();
    let tio_s = tio_bin.display().to_string();
    let baud_s = baud.to_string();
    format!(
        "#!/bin/sh\n\
# /// flipctl\n\
# name = \"UART tio\"\n\
# runtime = \"\"\n\
# fbdev = \"{term_s}\"\n\
# fbdev_args = [\"--\", \"{tio_s}\", \"-b\", \"{baud_s}\", \"{dev}\"]\n\
# ///\n\
exec {} -- {} -b {} {}\n",
        shell_quote(&term_s),
        shell_quote(&tio_s),
        shell_quote(&baud_s),
        shell_quote(dev),
    )
}

fn verify_private_dir(path: &Path, expected_uid: u32) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("handoff stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err("handoff runtime path is not a directory".into());
    }
    if meta.uid() != expected_uid {
        return Err("handoff runtime dir owner mismatch".into());
    }
    if (meta.mode() & 0o077) != 0 {
        return Err("handoff runtime dir must be mode 0700".into());
    }
    Ok(())
}

fn write_tio_handoff_script_in(
    runtime_root: &Path,
    expected_uid: u32,
    term_bin: &Path,
    tio_bin: &Path,
    baud: u32,
    dev: &str,
) -> Result<PathBuf, String> {
    if !runtime_root.is_absolute()
        || runtime_root == Path::new("/tmp")
        || runtime_root.starts_with("/var/tmp")
    {
        return Err("refusing unprotected handoff runtime path".into());
    }
    verify_private_dir(runtime_root, expected_uid)?;

    let dir = runtime_root.join("cz-probe");
    if !dir.exists() {
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("handoff dir: {e}"))?;
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("handoff dir chmod: {e}"))?;
    verify_private_dir(&dir, expected_uid)?;

    let content = build_tio_launcher_script(term_bin, tio_bin, baud, dev);
    let tmp_path = dir.join(format!(".uart-tio.{}.fap.sh", std::process::id()));
    let _ = fs::remove_file(&tmp_path);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp_path)
        .map_err(|e| format!("handoff script open: {e}"))?;
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o700)))
        .and_then(|()| file.flush())
    {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("handoff script write: {e}"));
    }
    drop(file);

    let script_path = dir.join("uart-tio.fap.sh");
    if fs::symlink_metadata(&script_path)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        let _ = fs::remove_file(&tmp_path);
        return Err("refusing symlinked handoff script".into());
    }
    fs::rename(&tmp_path, &script_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("handoff script commit: {e}")
    })?;
    Ok(script_path)
}

/// The caller closes its `UartSession` first: tio needs the port to itself.
pub fn launch_tio_in_cz_term(dev: &str, baud: u32) -> Result<String, String> {
    if !is_safe_dev_path(dev) || !is_valid_tio_baud(baud) {
        return Err("invalid serial target".into());
    }
    let tio_bin = find_executable(
        "CZ_PROBE_TIO_BIN",
        &["/usr/bin/tio", "/usr/local/bin/tio"],
        "tio",
    )
    .ok_or_else(|| "tio not installed".to_string())?;
    let term_bin = find_executable(
        "CZ_PROBE_TERM_BIN",
        &["/usr/bin/cz-term", "/usr/bin/cz-flipper-term"],
        "cz-term",
    )
    .ok_or_else(|| "cz-term not installed".to_string())?;
    if !is_safe_exec_path(&tio_bin) || !is_safe_exec_path(&term_bin) {
        return Err("invalid launcher executable path".into());
    }

    if let Some(sock_path) = std::env::var_os("FLIPCTL_SOCKET").filter(|s| !s.is_empty()) {
        // SAFETY: `getuid` has no preconditions.
        let uid = unsafe { libc::getuid() };
        let runtime_root = PathBuf::from(format!("/run/user/{uid}"));
        let script_path =
            write_tio_handoff_script_in(&runtime_root, uid, &term_bin, &tio_bin, baud, dev)?;
        cz_runner::register_temp(script_path.clone());

        let mut stream =
            UnixStream::connect(&sock_path).map_err(|e| format!("flipctl sock: {e}"))?;
        let line = format!("open {}\n", script_path.display());
        stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("flipctl send: {e}"))?;
        let _ = stream.flush();
        // Not on the UI thread: czctl answers only after the app ends.
        thread::spawn(move || {
            let mut reply = [0u8; 128];
            let _ = stream.read(&mut reply);
        });
        return Ok(format!("tio {baud} -> cz-term"));
    }

    Command::new(&term_bin)
        .args(["--", &tio_bin.display().to_string(), "-b", &baud.to_string(), dev])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cz-term launch: {e}"))?;
    Ok(format!("tio {baud} launched"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn scores_bootlogs_above_baud_mismatch_noise() {
        let bootlog = b"[    0.000000] Booting Linux on physical CPU 0x0\r\n\
[    0.124100] Console: colour dummy device 80x25\r\n\
root@target:~# \r\n";
        let nmea = b"$GNGGA,120000.00,3746.4940,N,12225.1640,W,1,09,1.0,15.0,M,,,,*55\r\n\
$GPRMC,120000.00,A,3746.4940,N,12225.1640,W,0.0,0.0,211226,,,A*6B\r\n";
        let ansi = b"\x1b[1;32mU-Boot 2025.01\x1b[0m\r\n\x1b[33mHit any key to stop\x1b[0m\r\n";
        let garbage: Vec<u8> = (0..120u8)
            .map(|i| match i % 5 {
                0 => 0xfe,
                1 => 0x80,
                2 => 0x00,
                3 => 0xff,
                _ => 0x1b,
            })
            .collect();
        let repeated = b"UUUUUUUUUUUUUUUUUUUUUUUUUUUUUUUU\r\n";

        let s_boot = score_baud_sample(bootlog);
        let s_nmea = score_baud_sample(nmea);
        let s_ansi = score_baud_sample(ansi);
        let s_junk = score_baud_sample(&garbage);
        let s_rep = score_baud_sample(repeated);

        assert!(s_boot.confident && s_boot.score >= 85, "{s_boot:?}");
        assert!(s_nmea.confident && s_nmea.score >= 85, "{s_nmea:?}");
        assert!(s_ansi.confident && s_ansi.score >= 80, "{s_ansi:?}");
        assert!(!s_junk.confident && s_junk.score <= 20, "{s_junk:?}");
        assert!(!s_rep.confident, "repeated char illusion must not lock: {s_rep:?}");

        let picked = pick_best_baud(&[(57_600, &garbage), (115_200, bootlog), (9_600, repeated)]);
        assert_eq!(picked.unwrap().0, 115_200);
    }

    #[test]
    fn sanitize_strips_ansi_and_control_bytes() {
        let raw = b"\x1b]0;title\x07\x1b[32mline one\x1b[0m\r\nline\x00two\r\nline three\r\nline four\r\n";
        let lines = sanitize_rx_lines(raw, 3);
        assert_eq!(lines, vec!["line.two", "line three", "line four"]);
    }

    #[test]
    fn pty_session_is_strictly_rx_only_and_closes_synchronously() {
        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        let mut name_buf = [0 as libc::c_char; 128];
        // SAFETY: stack buffers are valid for `openpty`.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                name_buf.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        let slave_name = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        // From here only the monitor thread has the slave open.
        unsafe {
            libc::close(slave);
            let flags = libc::fcntl(master, libc::F_GETFL, 0);
            libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = UartSession::start(slave_name.clone(), None, move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();

        // The flush at the start would drop bytes written too early.
        let mut ready = false;
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        let mut seen_events = Vec::new();
        while Instant::now() < ready_deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(20)) {
                let is_testing = matches!(ev, UartEvent::TestingBaud { .. });
                seen_events.push(ev);
                if is_testing {
                    ready = true;
                    break;
                }
            }
        }
        assert!(ready, "PTY worker did not enter RX scan: {seen_events:?}");

        let boot = b"U-Boot 2025.01 (CardputerZero)\r\nDRAM: 512 MiB\r\nStarting kernel ...\r\n";
        let written = unsafe { libc::write(master, boot.as_ptr().cast(), boot.len()) };
        assert_eq!(written as usize, boot.len());

        let mut locked = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
                if let UartEvent::Locked { baud, preview, .. } = &ev {
                    assert_eq!(*baud, 115_200);
                    assert!(preview.iter().any(|l| l.contains("U-Boot")), "{preview:?}");
                    locked = true;
                    break;
                }
                seen_events.push(ev);
            }
        }
        assert!(locked, "expected PTY monitor to auto-lock at 115200: {seen_events:?}");

        let mut tx_check = [0u8; 64];
        let n = unsafe { libc::read(master, tx_check.as_mut_ptr().cast(), tx_check.len()) };
        assert!(n <= 0, "expected zero TX bytes, got {n}: {:?}", &tx_check[..n.max(0) as usize]);

        session.close_now();
        assert!(session.is_fd_closed());
        unsafe {
            libc::close(master);
        }
    }

    #[test]
    fn launcher_reports_missing_tio_and_builds_cz_term_script() {
        let prev = std::env::var_os("CZ_PROBE_TIO_BIN");
        std::env::set_var("CZ_PROBE_TIO_BIN", "none");
        let err = launch_tio_in_cz_term("/dev/ttyUSB0", 115_200).unwrap_err();
        assert_eq!(err, "tio not installed");
        match prev {
            Some(v) => std::env::set_var("CZ_PROBE_TIO_BIN", v),
            None => std::env::remove_var("CZ_PROBE_TIO_BIN"),
        }

        let script = build_tio_launcher_script(
            Path::new("/usr/bin/cz-term"),
            Path::new("/usr/bin/tio"),
            115_200,
            "/dev/ttyUSB0",
        );
        assert!(script.contains("# fbdev = \"/usr/bin/cz-term\""));
        assert!(script.contains("exec '/usr/bin/cz-term' -- '/usr/bin/tio' -b '115200' '/dev/ttyUSB0'"));
    }

    #[test]
    fn strict_dev_baud_and_private_runtime_handoff_validation() {
        for ok_dev in [
            "/dev/ttyUSB0",
            "/dev/ttyACM1",
            "/dev/ttyS0",
            "/dev/ttyAMA0",
            "/dev/pts/4",
            "/dev/serial/by-id/usb-FTDI_FT232R_USB_UART-if00-port0",
        ] {
            assert!(is_safe_dev_path(ok_dev), "expected valid serial dev: {ok_dev}");
        }
        for bad_dev in [
            "",
            "ttyUSB0",
            "/etc/passwd",
            "/tmp/ttyUSB0",
            "/var/tmp/ttyUSB0",
            "/dev/../etc/passwd",
            "/dev/sda",
            "/dev/null",
            "/dev/ttyUSB",
            "/dev/ttyUSB0/",
            "/dev/ttyUSB0;id",
            "/dev/ttyUSB0\"x",
            "/dev/.ttyUSB0",
        ] {
            assert!(!is_safe_dev_path(bad_dev), "expected rejected dev: {bad_dev}");
        }
        assert!(is_valid_tio_baud(9_600) && is_valid_tio_baud(115_200));
        for bad_baud in [0, 1, 75, 12_345, 999_999_999] {
            assert!(!is_valid_tio_baud(bad_baud), "expected rejected baud: {bad_baud}");
        }
        assert_eq!(
            launch_tio_in_cz_term("/etc/passwd", 115_200).unwrap_err(),
            "invalid serial target"
        );
        assert_eq!(
            launch_tio_in_cz_term("/dev/ttyUSB0", 12_345).unwrap_err(),
            "invalid serial target"
        );

        let uid = unsafe { libc::getuid() };
        let term = Path::new("/usr/bin/cz-term");
        let tio = Path::new("/usr/bin/tio");
        assert!(write_tio_handoff_script_in(Path::new("/tmp"), uid, term, tio, 115_200, "/dev/ttyUSB0").is_err());
        assert!(write_tio_handoff_script_in(Path::new("/var/tmp"), uid, term, tio, 115_200, "/dev/ttyUSB0").is_err());
        assert!(write_tio_handoff_script_in(Path::new("/var/tmp/cz-probe-rt"), uid, term, tio, 115_200, "/dev/ttyUSB0").is_err());

        let base = std::env::temp_dir().join(format!("cz-probe-rt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            write_tio_handoff_script_in(&base, uid, term, tio, 115_200, "/dev/ttyUSB0").is_err(),
            "world-readable 0755 runtime root must be rejected"
        );

        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let script_path =
            write_tio_handoff_script_in(&base, uid, term, tio, 115_200, "/dev/ttyUSB0").unwrap();
        let dir_mode = fs::symlink_metadata(base.join("cz-probe")).unwrap().mode() & 0o777;
        let file_mode = fs::symlink_metadata(&script_path).unwrap().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o700);
        let body = fs::read_to_string(&script_path).unwrap();
        assert!(body.contains("exec '/usr/bin/cz-term' -- '/usr/bin/tio' -b '115200' '/dev/ttyUSB0'"));
        let _ = fs::remove_dir_all(&base);
    }
}
