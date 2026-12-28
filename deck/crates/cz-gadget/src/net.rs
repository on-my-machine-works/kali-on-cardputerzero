//! The USB network port `usb0`.

use std::fs;

use cz_os::run::{checked, quiet};
use cz_os::{files, out};

use super::{Device, Result};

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
}
