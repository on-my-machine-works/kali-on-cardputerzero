//! The USB network port `usb0`.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use cz_os::run::{checked, quiet};
use cz_os::{files, out};

use super::{Device, Result, OWNER};

const ADDRESS: &str = "10.55.0.1/24";
const COMPUTER: &str = "10.55.0.2";
const DHCP_PID: &str = "run/cz-flipper-usb-dhcp.pid";

impl Device {
    /// With `is_alone`, the device has an address and gives one to the computer. Without, the
    /// port waits for a bridge.
    pub fn net_up(&self, is_alone: bool) -> Result {
        self.wait(800);
        let ports = self.path("sys/class/net");
        let Some(port) = ["usb0", "flipusb0"]
            .into_iter()
            .find(|port| ports.join(port).exists())
        else {
            return Ok(());
        };
        let failed = || format!("ERROR: {port} did not come up");
        if !checked(&["ip", "link", "set", port, "up"]) {
            return Err(failed());
        }
        if !is_alone {
            out::line(format!("{port} link UP for @Router br-lan bridge"));
            return Ok(());
        }
        if !checked(&["ip", "addr", "replace", ADDRESS, "dev", port]) {
            return Err(failed());
        }
        // No router and no DNS server in the answer, so the computer keeps its own internet.
        let interface = format!("--interface={port}");
        let range = format!("--dhcp-range={COMPUTER},{COMPUTER},255.255.255.0,1h");
        let pid = format!("--pid-file={}", self.path(DHCP_PID).display());
        #[rustfmt::skip]
        quiet(&[
            "dnsmasq", "--conf-file=/dev/null", "--port=0", &interface, "--bind-dynamic",
            "--dhcp-authoritative", "--leasefile-ro", &range, "--dhcp-option=3", "--dhcp-option=6",
            &pid,
        ]);
        // A desktop that is shared over USB could not use the address before it was there.
        let vnc = self.path("home/kali/.config/czctl/desktop_vnc_mode");
        let is_shared = fs::metadata(&vnc).is_ok_and(|m| m.is_file())
            && files::text(&vnc).split_whitespace().collect::<String>() == "usb";
        if is_shared {
            quiet(&["systemctl", "restart", "cz-desktop-vnc.service"]);
        }
        out::line(format!(
            "{port} up at {ADDRESS} (SSH: kali@10.55.0.1 | Web UI: http://10.55.0.1:8899/)"
        ));
        Ok(())
    }

    /// The number in an old file can belong to another program by now.
    pub fn stop_net(&self) {
        self.stop_proxy();
        let file = self.path(DHCP_PID);
        let pid = files::text(&file).trim().parse::<libc::pid_t>();
        if let Ok(pid @ 2..) = pid {
            if files::text(format!("/proc/{pid}/comm")).trim() == "dnsmasq" {
                // SAFETY: it only sends a signal.
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        }
        let _ = files::remove(&file);
    }

    /// Ends the SOCKS proxy that the Web KVM started on the USB address. The file with its number
    /// belongs to the user, so it can hold anything, and this runs as root.
    fn stop_proxy(&self) {
        let Ok(owner) = self.user(OWNER) else { return };
        let file = self.path(format!("run/user/{}/cz-microsocks.pid", owner.uid));
        let Some(pid) = pid_in_file_of(&file, owner.uid) else {
            return;
        };
        // From here on, the number cannot pass to another program.
        // SAFETY: plain values, and the new descriptor has no other owner.
        let process = unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0) as RawFd;
            if fd < 0 {
                return;
            }
            OwnedFd::from_raw_fd(fd)
        };
        if is_program_of(pid, "microsocks", owner.uid) {
            // SAFETY: it only sends a signal, and no siginfo is given.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    process.as_raw_fd(),
                    libc::SIGTERM,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
        }
    }
}

/// Follows no link, and does not wait for the other end of a pipe.
fn pid_in_file_of(path: &Path, uid: u32) -> Option<libc::pid_t> {
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != uid {
        return None;
    }
    let mut text = String::new();
    file.take(16).read_to_string(&mut text).ok()?;
    text.trim().parse().ok().filter(|pid| *pid > 1)
}

/// A program with more rights than the user has another number in one of the four places.
fn is_program_of(pid: libc::pid_t, name: &str, uid: u32) -> bool {
    let status = files::text(format!("/proc/{pid}/status"));
    let uids = status.lines().find_map(|line| line.strip_prefix("Uid:"));
    let uids: Vec<_> = uids.unwrap_or_default().split_whitespace().collect();
    files::text(format!("/proc/{pid}/comm")).trim() == name
        && uids.len() == 4
        && uids.iter().all(|id| *id == uid.to_string())
}
