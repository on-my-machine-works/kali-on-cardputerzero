// SPDX-License-Identifier: MIT

use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;

pub fn hid_translate_keyboard_report(pkt: &[u8]) -> Option<[u8; 8]> {
    if pkt.len() == 8 {
        let mut out = [0u8; 8];
        out[0] = pkt[0];
        out[2..8].copy_from_slice(&pkt[2..8]);
        return Some(out);
    }
    if pkt.len() >= 9 && pkt[0] == 0x01 {
        let mut out = [0u8; 8];
        out[0] = pkt[1];
        out[2..8].copy_from_slice(&pkt[3..9]);
        return Some(out);
    }
    None
}

fn c_access(path: &str, mode: libc::c_int) -> bool {
    let Ok(cp) = CString::new(path) else {
        return false;
    };
    unsafe { libc::access(cp.as_ptr(), mode) == 0 }
}

pub fn hid_target_path() -> Option<String> {
    if let Ok(p) = env::var("CZ_UNLEASHED_HID_OUT") {
        if !p.is_empty() {
            return Some(p);
        }
    }
    if c_access("/dev/hidg0", libc::W_OK) {
        return Some("/dev/hidg0".to_string());
    }
    None
}

pub fn usb_otg_configured() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/udc") else {
        return true;
    };
    let mut any = false;
    for ent in entries.flatten() {
        any = true;
        if let Ok(st) = fs::read_to_string(ent.path().join("state")) {
            if st.trim() == "configured" {
                return true;
            }
        }
    }
    !any
}

pub fn should_attach() -> bool {
    if let Ok(v) = env::var("CZ_UNLEASHED_USB") {
        if !v.is_empty() {
            return v != "0" && v != "off";
        }
    }
    if Path::new("usb.want").exists() {
        return true;
    }
    if env::var("CZ_UNLEASHED_HID_OUT")
        .ok()
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if (c_access("/dev/hidg0", libc::W_OK) || c_access("/dev/ttyGS0", libc::R_OK | libc::W_OK))
        && usb_otg_configured()
    {
        return true;
    }
    false
}

fn fd_write_all(fd: RawFd, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let w = unsafe { libc::write(fd, data.as_ptr() as *const _, data.len()) };
        if w < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if w == 0 {
            return false;
        }
        data = &data[w as usize..];
    }
    true
}

fn fd_read_exact(fd: RawFd, stop_fd: RawFd, mut out: &mut [u8], timeout_ms: i32) -> bool {
    while !out.is_empty() {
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
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if rc == 0 || (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            return false;
        }
        let r = unsafe { libc::read(fd, out.as_mut_ptr() as *mut _, out.len()) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if r == 0 {
            return false;
        }
        out = &mut out[r as usize..];
    }
    true
}

fn usbip_submit_in(
    fd: RawFd,
    seq: u32,
    devid: u32,
    ep: u32,
    length: u32,
    setup: Option<&[u8; 8]>,
) -> bool {
    let mut hdr = [0u8; 48];
    hdr[0..4].copy_from_slice(&1u32.to_be_bytes());
    hdr[4..8].copy_from_slice(&seq.to_be_bytes());
    hdr[8..12].copy_from_slice(&devid.to_be_bytes());
    hdr[12..16].copy_from_slice(&1u32.to_be_bytes());
    hdr[16..20].copy_from_slice(&ep.to_be_bytes());
    hdr[20..24].copy_from_slice(&0x200u32.to_be_bytes());
    hdr[24..28].copy_from_slice(&length.to_be_bytes());
    hdr[32..36].copy_from_slice(&u32::MAX.to_be_bytes());
    if let Some(st) = setup {
        hdr[40..48].copy_from_slice(st);
    }
    fd_write_all(fd, &hdr)
}

fn usbip_discover_hid_ep(fd: RawFd, stop_fd: RawFd, seq: &mut u32, devid: u32) -> u32 {
    let setup = [0x80u8, 0x06, 0x00, 0x02, 0x00, 0x00, 0xff, 0x00];
    *seq += 1;
    if !usbip_submit_in(fd, *seq, devid, 0, 255, Some(&setup)) {
        return 1;
    }
    let mut rhdr = [0u8; 48];
    if !fd_read_exact(fd, stop_fd, &mut rhdr, 1000) {
        return 1;
    }
    let cmd = u32::from_be_bytes(rhdr[0..4].try_into().unwrap());
    let status = i32::from_be_bytes(rhdr[20..24].try_into().unwrap());
    let actual = u32::from_be_bytes(rhdr[24..28].try_into().unwrap()) as usize;
    if cmd != 3 || actual > 512 {
        return 1;
    }
    let mut desc = [0u8; 512];
    if actual > 0 && !fd_read_exact(fd, stop_fd, &mut desc[..actual], 1000) {
        return 1;
    }
    if status != 0 {
        return 1;
    }
    let mut in_hid_if = false;
    let mut off = 0usize;
    while off + 2 <= actual {
        let blen = desc[off] as usize;
        let btype = desc[off + 1];
        if blen < 2 || off + blen > actual {
            break;
        }
        if btype == 4 && blen >= 9 {
            in_hid_if = desc[off + 5] == 3;
        } else if btype == 5 && blen >= 7 && in_hid_if {
            let addr = desc[off + 2];
            let attr = desc[off + 3];
            if (addr & 0x80) != 0 && (attr & 0x03) == 3 && (addr & 0x0f) != 0 {
                return (addr & 0x0f) as u32;
            }
        }
        off += blen;
    }
    1
}

pub fn forward_hid_session(usbip_sock: &Path, hid_path: &str, stop_fd: RawFd) {
    let Ok(mut hid_file) = OpenOptions::new()
        .write(true)
        .create(true)
        .append(true)
        .custom_flags(libc::O_NONBLOCK)
        .mode(0o600)
        .open(hid_path)
    else {
        return;
    };
    let is_reg = hid_file
        .metadata()
        .map(|m| !m.file_type().is_char_device())
        .unwrap_or(false);
    let hid_fd = hid_file.as_raw_fd();

    let Ok(ufd_stream) = UnixStream::connect(usbip_sock) else {
        return;
    };
    let ufd = ufd_stream.as_raw_fd();

    let mut req = [0u8; 40];
    req[0..2].copy_from_slice(&0x0111u16.to_be_bytes());
    req[2..4].copy_from_slice(&0x8003u16.to_be_bytes());
    req[8..11].copy_from_slice(b"1-1");
    let mut rep_hdr = [0u8; 8];
    let mut dev_blk = [0u8; 0x138];
    if !fd_write_all(ufd, &req)
        || !fd_read_exact(ufd, stop_fd, &mut rep_hdr, 1000)
        || u16::from_be_bytes([rep_hdr[2], rep_hdr[3]]) != 0x0003
        || u32::from_be_bytes(rep_hdr[4..8].try_into().unwrap()) != 0
        || !fd_read_exact(ufd, stop_fd, &mut dev_blk, 1000)
    {
        return;
    }

    let busnum = u32::from_be_bytes(dev_blk[288..292].try_into().unwrap());
    let devnum = u32::from_be_bytes(dev_blk[292..296].try_into().unwrap());
    let devid = (busnum << 16) | (devnum & 0xffff);
    let mut seq = 0u32;
    let ep_in = usbip_discover_hid_ep(ufd, stop_fd, &mut seq, devid);

    let write_rep = |f: &mut fs::File, rep: &[u8; 8]| -> bool {
        if !is_reg {
            let mut pfd = libc::pollfd {
                fd: hid_fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 60) };
            if rc <= 0 || (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                return false;
            }
        }
        f.write_all(rep).is_ok()
    };

    let mut wrote_nonzero = false;
    loop {
        seq += 1;
        if !usbip_submit_in(ufd, seq, devid, ep_in, 64, None) {
            break;
        }
        let mut rhdr = [0u8; 48];
        if !fd_read_exact(ufd, stop_fd, &mut rhdr, -1) {
            break;
        }
        let cmd = u32::from_be_bytes(rhdr[0..4].try_into().unwrap());
        let status = i32::from_be_bytes(rhdr[20..24].try_into().unwrap());
        let actual = u32::from_be_bytes(rhdr[24..28].try_into().unwrap()) as usize;
        if cmd != 3 || actual > 64 {
            break;
        }
        let mut pkt = [0u8; 64];
        if actual > 0 && !fd_read_exact(ufd, stop_fd, &mut pkt[..actual], 1000) {
            break;
        }
        if status != 0 {
            break;
        }
        if let Some(out) = hid_translate_keyboard_report(&pkt[..actual]) {
            let _ = write_rep(&mut hid_file, &out);
            wrote_nonzero = out.iter().any(|&b| b != 0);
        }
    }

    if wrote_nonzero {
        let _ = write_rep(&mut hid_file, &[0u8; 8]);
    }
}

pub fn relay_ttygs0_session(usb_sock: &Path, stop_fd: RawFd) {
    if !c_access("/dev/ttyGS0", libc::R_OK | libc::W_OK) || !usb_otg_configured() {
        return;
    }
    let ctty = CString::new("/dev/ttyGS0").unwrap();
    let tty_fd = unsafe {
        libc::open(
            ctty.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if tty_fd < 0 {
        return;
    }
    unsafe {
        let mut tio: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(tty_fd, &mut tio) == 0 {
            libc::cfmakeraw(&mut tio);
            let _ = libc::tcsetattr(tty_fd, libc::TCSANOW, &tio);
        }
    }

    let Ok(sfd_stream) = UnixStream::connect(usb_sock) else {
        unsafe { libc::close(tty_fd) };
        return;
    };
    let sfd = sfd_stream.as_raw_fd();
    let mut buf = [0u8; 1024];

    loop {
        let mut pfds = [
            libc::pollfd {
                fd: stop_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: tty_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: sfd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 3, 1000) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
        if rc == 0 {
            if !usb_otg_configured() {
                break;
            }
            continue;
        }
        if (pfds[1].revents & libc::POLLIN) != 0 {
            let n = unsafe { libc::read(tty_fd, buf.as_mut_ptr() as *mut _, buf.len()) };
            if n <= 0 || !fd_write_all(sfd, &buf[..n as usize]) {
                break;
            }
        }
        if (pfds[2].revents & libc::POLLIN) != 0 {
            let n = unsafe { libc::read(sfd, buf.as_mut_ptr() as *mut _, buf.len()) };
            if n <= 0 || !fd_write_all(tty_fd, &buf[..n as usize]) {
                break;
            }
        }
        if ((pfds[1].revents | pfds[2].revents) & (libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
    }

    unsafe { libc::close(tty_fd) };
}
