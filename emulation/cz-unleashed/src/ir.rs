// SPDX-License-Identifier: MIT

use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::RawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::hw::hmp_exec_lines;

const LIRC_MODE_PULSE: u32 = 0x0000_0002;
const LIRC_MODE_MODE2: u32 = 0x0000_0004;
const LIRC_CAN_SEND_PULSE: u32 = 0x0000_0002;
const LIRC_CAN_SET_SEND_CARRIER: u32 = 0x0000_0100;
const LIRC_CAN_SET_SEND_DUTY_CYCLE: u32 = 0x0000_0200;
const LIRC_CAN_REC_MODE2: u32 = 0x0004_0000;
const LIRC_MODE2_MASK: u32 = 0xff00_0000;
const LIRC_MODE2_SPACE: u32 = 0x0000_0000;
const LIRC_MODE2_PULSE: u32 = 0x0100_0000;
const LIRC_MODE2_TIMEOUT: u32 = 0x0300_0000;
const LIRC_VALUE_MASK: u32 = 0x00ff_ffff;
const CZ_IR_MAX_PULSES: usize = 4096;

// Linux _IOR('i', 0x00, u32) and _IOW('i', ..., u32)
const LIRC_GET_FEATURES: libc::c_ulong = 0x8004_6900;
const LIRC_SET_SEND_MODE: libc::c_ulong = 0x4004_6911;
const LIRC_SET_REC_MODE: libc::c_ulong = 0x4004_6912;
const LIRC_SET_SEND_CARRIER: libc::c_ulong = 0x4004_6913;
const LIRC_SET_SEND_DUTY_CYCLE: libc::c_ulong = 0x4004_6915;

pub fn parse_flipper_ir_text(text: &str) -> Option<(u32, u32, Vec<u32>)> {
    let mut freq: u32 = 38_000;
    let mut duty: u32 = 33;
    let mut pulses: Vec<u32> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches(['\r', ' ']);
        if let Some(rest) = line.strip_prefix("frequency:") {
            if let Ok(v) = rest.trim().parse::<u32>() {
                if (10_000..=100_000).contains(&v) {
                    freq = v;
                }
            }
        } else if let Some(rest) = line.strip_prefix("duty_cycle:") {
            if let Ok(d) = rest.trim().parse::<f64>() {
                if d > 0.01 && d <= 1.0 {
                    duty = (d * 100.0 + 0.5) as u32;
                } else if d > 1.0 && d <= 99.0 {
                    duty = (d + 0.5) as u32;
                }
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            pulses.clear();
            for tok in rest.split_whitespace() {
                if pulses.len() >= CZ_IR_MAX_PULSES {
                    break;
                }
                let Ok(v) = tok.parse::<u32>() else {
                    break;
                };
                pulses.push(v.clamp(1, LIRC_VALUE_MASK));
            }
            if !pulses.is_empty() {
                break;
            }
        }
    }

    if !pulses.is_empty() && pulses.len().is_multiple_of(2) {
        pulses.pop();
    }
    if pulses.is_empty() {
        return None;
    }
    Some((freq.clamp(20_000, 60_000), duty.clamp(10, 90), pulses))
}

fn query_lirc_features(node: &str) -> Option<u32> {
    let cpath = CString::new(node).ok()?;
    for mode in [libc::O_RDWR, libc::O_RDONLY, libc::O_WRONLY] {
        let fd = unsafe { libc::open(cpath.as_ptr(), mode | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        let mut feat: u32 = 0;
        let rc = unsafe { libc::ioctl(fd, LIRC_GET_FEATURES as _, &mut feat) };
        unsafe { libc::close(fd) };
        if rc == 0 {
            return Some(feat);
        }
    }
    None
}

pub fn discover_nodes(allow_rx: bool) -> (String, String) {
    let mut tx = env::var("CZ_UNLEASHED_IR_TX").unwrap_or_default();
    let mut rx = if allow_rx {
        env::var("CZ_UNLEASHED_IR_RX").unwrap_or_default()
    } else {
        String::new()
    };

    for idx in 0..8 {
        if !tx.is_empty() && (!allow_rx || !rx.is_empty()) {
            break;
        }
        let node = format!("/dev/lirc{idx}");
        if !Path::new(&node).exists() {
            continue;
        }
        if let Some(feat) = query_lirc_features(&node) {
            if tx.is_empty() && (feat & LIRC_CAN_SEND_PULSE) != 0 {
                tx = node.clone();
            }
            if allow_rx && rx.is_empty() && (feat & LIRC_CAN_REC_MODE2) != 0 {
                rx = node.clone();
            }
            continue;
        }
        let uev_path = format!("/sys/class/lirc/lirc{idx}/device/uevent");
        if let Ok(uev) = fs::read_to_string(uev_path) {
            if tx.is_empty() && uev.contains("ir-tx") {
                tx = node;
            } else if allow_rx && rx.is_empty() && uev.contains("ir_recv") {
                rx = node;
            }
        }
    }
    (tx, rx)
}

pub fn lirc_transmit(dev: &str, carrier_hz: u32, duty_pct: u32, pulses: &[u32]) -> bool {
    if pulses.is_empty() {
        return false;
    }
    if let Ok(tx_log) = env::var("CZ_UNLEASHED_IR_TX_LOG") {
        if !tx_log.is_empty() {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600).open(&tx_log)
            {
                let preview: Vec<String> = pulses.iter().take(8).map(|v| v.to_string()).collect();
                let _ = writeln!(
                    f,
                    "freq={carrier_hz} duty={duty_pct} count={} data={}",
                    pulses.len(),
                    preview.join(",")
                );
            }
            if dev.is_empty() {
                return true;
            }
        }
    }
    if dev.is_empty() {
        return false;
    }
    let Ok(cdev) = CString::new(dev) else {
        return false;
    };
    let fd = unsafe { libc::open(cdev.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    let mut features: u32 = 0;
    unsafe {
        let _ = libc::ioctl(fd, LIRC_GET_FEATURES as _, &mut features);
    }
    let mode: u32 = LIRC_MODE_PULSE;
    if unsafe { libc::ioctl(fd, LIRC_SET_SEND_MODE as _, &mode) } < 0 {
        unsafe { libc::close(fd) };
        return false;
    }
    if features == 0 || (features & LIRC_CAN_SET_SEND_CARRIER) != 0 {
        unsafe {
            let _ = libc::ioctl(fd, LIRC_SET_SEND_CARRIER as _, &carrier_hz);
        }
    }
    if features == 0 || (features & LIRC_CAN_SET_SEND_DUTY_CYCLE) != 0 {
        unsafe {
            let _ = libc::ioctl(fd, LIRC_SET_SEND_DUTY_CYCLE as _, &duty_pct);
        }
    }
    let bytes = std::mem::size_of_val(pulses);
    let written = unsafe { libc::write(fd, pulses.as_ptr() as *const _, bytes) };
    unsafe { libc::close(fd) };
    written == (bytes as isize)
}

pub fn transmit_flipper_file(tx_dev: &str, ir_path: &str) -> bool {
    if ir_path.is_empty() {
        return false;
    }
    let Ok(txt) = fs::read_to_string(ir_path) else {
        return false;
    };
    if ir_path != "ir-tx/latest.ir" {
        let _ = fs::rename(ir_path, "ir-tx/latest.ir");
    }
    let Some((freq, duty, pulses)) = parse_flipper_ir_text(&txt) else {
        return false;
    };
    lirc_transmit(tx_dev, freq, duty, &pulses)
}

fn inject_rx_pulses(mon_sock: &Path, pulses: &[u32]) -> bool {
    let mut len = pulses.len();
    if len > 0 && len.is_multiple_of(2) {
        len -= 1;
    }
    if len < 3 {
        return false;
    }
    let mut cmd = String::with_capacity(len * 8 + 32);
    cmd.push_str("qom-set /machine/ir rx ");
    for (idx, p) in pulses[..len].iter().enumerate() {
        if idx > 0 {
            cmd.push(',');
        }
        cmd.push_str(&p.to_string());
    }
    cmd.push('\n');
    hmp_exec_lines(mon_sock, &cmd)
}

pub fn rx_capture_loop<F>(
    rx_dev: &str,
    mon_sock: &Path,
    stop_fd: RawFd,
    paused: &AtomicBool,
    on_rx: F,
) where
    F: Fn(),
{
    if rx_dev.is_empty() {
        return;
    }
    let Ok(cdev) = CString::new(rx_dev) else {
        return;
    };
    let fd = unsafe { libc::open(cdev.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        return;
    }
    let mode: u32 = LIRC_MODE_MODE2;
    unsafe {
        let _ = libc::ioctl(fd, LIRC_SET_REC_MODE as _, &mode);
    }
    let mut drain = [0u32; 64];
    while unsafe { libc::read(fd, drain.as_mut_ptr() as *mut _, std::mem::size_of_val(&drain)) } > 0
    {
    }

    let mut pulses: Vec<u32> = Vec::with_capacity(256);
    loop {
        let timeout_ms = if pulses.is_empty() { -1 } else { 75 };
        let mut pfds = [
            libc::pollfd {
                fd: stop_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
        if rc == 0 {
            if pulses.len() >= 3 && !paused.load(Ordering::Relaxed) && inject_rx_pulses(mon_sock, &pulses) {
                on_rx();
            }
            pulses.clear();
            continue;
        }
        if (pfds[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
            break;
        }
        let mut samples = [0u32; 64];
        let n = unsafe {
            libc::read(
                fd,
                samples.as_mut_ptr() as *mut _,
                std::mem::size_of_val(&samples),
            )
        };
        if n <= 0 {
            continue;
        }
        let words = (n as usize) / std::mem::size_of::<u32>();
        let mut end_burst = false;
        for &s in &samples[..words] {
            let kind = s & LIRC_MODE2_MASK;
            let dur = s & LIRC_VALUE_MASK;
            if dur == 0 {
                continue;
            }
            if kind == LIRC_MODE2_PULSE {
                if pulses.len().is_multiple_of(2) {
                    if pulses.len() < CZ_IR_MAX_PULSES {
                        pulses.push(dur);
                    }
                } else if let Some(last) = pulses.last_mut() {
                    *last = last.saturating_add(dur);
                }
            } else if kind == LIRC_MODE2_SPACE {
                if pulses.is_empty() {
                    continue;
                }
                if dur >= 65_000 {
                    end_burst = true;
                    break;
                }
                if pulses.len() % 2 == 1 {
                    if pulses.len() < CZ_IR_MAX_PULSES {
                        pulses.push(dur);
                    }
                } else if let Some(last) = pulses.last_mut() {
                    *last = last.saturating_add(dur);
                }
            } else if kind == LIRC_MODE2_TIMEOUT && !pulses.is_empty() {
                end_burst = true;
                break;
            }
        }
        if end_burst || pulses.len() >= CZ_IR_MAX_PULSES - 1 {
            if pulses.len() >= 3 && !paused.load(Ordering::Relaxed) && inject_rx_pulses(mon_sock, &pulses) {
                on_rx();
            }
            pulses.clear();
        }
    }
    unsafe { libc::close(fd) };
}
