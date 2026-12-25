// SPDX-License-Identifier: MIT

mod assets;
mod audio;
mod ble;
mod cap;
mod draw;
mod firmware;
mod hw;
mod ir;
mod launcher;
mod nfc;
mod protocol;
mod st25;
mod subghz;
mod usb;
mod wayland;

use std::env;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::audio::PiezoEngine;
use crate::draw::{CzUiState, Framebuffer, InfoConfirm, SetupCard};
use crate::firmware::{InstallProgress, ReleaseAsset};
use crate::hw::{
    battery_format_hmp, battery_read_host, hmp_exec_lines, load_lcd_override, load_os_theme,
    os_theme_to_lcd_mode, poll_host_status, save_lcd_override, CzHostStatus,
};
use crate::protocol::{consume, PanelState};
use crate::wayland::{InputAction, WaylandWindow, WlEvent};

static QUITTING: AtomicBool = AtomicBool::new(false);
static RESUMED: AtomicBool = AtomicBool::new(false);
static PAUSED_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn on_quit_sig(_: libc::c_int) {
    QUITTING.store(true, Ordering::Relaxed);
}

extern "C" fn on_resume_sig(_: libc::c_int) {
    RESUMED.store(true, Ordering::Relaxed);
}

fn make_pipe(nonblock_read: bool, nonblock_write: bool) -> Option<(RawFd, RawFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return None;
    }
    if nonblock_read {
        unsafe {
            let fl = libc::fcntl(fds[0], libc::F_GETFL);
            let _ = libc::fcntl(fds[0], libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
    if nonblock_write {
        unsafe {
            let fl = libc::fcntl(fds[1], libc::F_GETFL);
            let _ = libc::fcntl(fds[1], libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
    Some((fds[0], fds[1]))
}

#[inline]
fn ping_fd(fd: RawFd) {
    if fd >= 0 {
        let b = [1u8];
        unsafe {
            let _ = libc::write(fd, b.as_ptr() as *const _, 1);
        }
    }
}

#[inline]
fn drain_fd(fd: RawFd) {
    if fd >= 0 {
        let mut buf = [0u8; 128];
        while unsafe { libc::read(fd, buf.as_mut_ptr() as *mut _, buf.len()) } > 0 {}
    }
}

struct SharedState {
    panel: PanelState,
    visual_dirty: bool,
    disconnected: bool,
    host_status: CzHostStatus,
    pending_ir_file: String,
    queued_ir_seq: u32,
    handled_ir_seq: u32,
}

fn launch_qemu(qemu_exe: &Path) -> Result<(libc::pid_t, RawFd, RawFd), String> {
    for f in [
        "monitor.sock",
        "usb.sock",
        "usbip.sock",
        "ble.sock",
        "ble.status",
        "subghz.sock",
        "cap.status",
        "nfc.sock",
        "nfc.status",
    ] {
        let _ = fs::remove_file(f);
    }
    let mut to_guest = [0; 2];
    let mut from_guest = [0; 2];
    if unsafe { libc::pipe(to_guest.as_mut_ptr()) } != 0
        || unsafe { libc::pipe(from_guest.as_mut_ptr()) } != 0
    {
        return Err("pipe failed".to_string());
    }

    let c_exe = CString::new(qemu_exe.to_string_lossy().as_bytes())
        .map_err(|_| "invalid qemu path".to_string())?;
    let args_c: Vec<CString> = [
        qemu_exe.to_string_lossy().as_ref(),
        "-M",
        "flipper-zero,name=Kali,lcd-scale=2,nvram=nvram.bin,enclave=enclave.keys,radio=radio.state,usb-cable=off,usb-serial=usbcdc,usbip=usbip",
        "-accel",
        "tcg,tb-size=8",
        "-drive",
        "if=pflash,format=raw,file=flash.img",
        "-drive",
        "if=sd,format=raw,file=sd.img",
        "-rtc",
        "base=localtime",
        "-display",
        "none",
        "-monitor",
        "unix:monitor.sock,server=on,wait=off",
        "-chardev",
        "socket,id=usbcdc,path=usb.sock,server=on,wait=off",
        "-chardev",
        "socket,id=usbip,path=usbip.sock,server=on,wait=off",
        "-chardev",
        "socket,id=ble,path=ble.sock,server=on,wait=off",
        "-global",
        "stm32wb55-ipcc.ble-link=ble",
        "-global",
        "flipper-ir.tx-dir=ir-tx",
        "-chardev",
        "socket,id=subghz,path=subghz.sock,server=on,wait=off",
        "-global",
        "cc1101.link=subghz",
        "-chardev",
        "socket,id=nfc,path=nfc.sock,server=on,wait=off",
        "-global",
        "st25r3916.link=nfc",
        "-serial",
        "file:uart.log",
        "-chardev",
        "stdio,id=panel,signal=off",
        "-global",
        "flipper-panel.link=panel",
        "-audiodev",
        "none,id=nosound",
    ]
    .iter()
    .map(|s| CString::new(*s).unwrap())
    .collect();
    let mut argv_ptrs: Vec<*const libc::c_char> = args_c.iter().map(|c| c.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());

    let parent = unsafe { libc::getpid() };
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err("fork failed".to_string());
    }
    if pid == 0 {
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 || libc::getppid() != parent
            {
                libc::_exit(126);
            }
            if libc::dup2(to_guest[0], 0) < 0 || libc::dup2(from_guest[1], 1) < 0 {
                libc::_exit(126);
            }
            libc::close(to_guest[0]);
            libc::close(to_guest[1]);
            libc::close(from_guest[0]);
            libc::close(from_guest[1]);
            let clog = CString::new("engine.log").unwrap();
            let log_fd = libc::open(
                clog.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o600,
            );
            if log_fd >= 0 {
                libc::dup2(log_fd, 2);
                libc::close(log_fd);
            }
            libc::execv(c_exe.as_ptr(), argv_ptrs.as_ptr());
            libc::_exit(127);
        }
    }

    unsafe {
        libc::close(to_guest[0]);
        libc::close(from_guest[1]);
        let _ = libc::fcntl(to_guest[1], libc::F_SETFD, libc::FD_CLOEXEC);
        let _ = libc::fcntl(from_guest[0], libc::F_SETFD, libc::FD_CLOEXEC);
    }
    Ok((pid, to_guest[1], from_guest[0]))
}

fn spawn_ble_daemon_child(self_exe: &Path) -> Option<libc::pid_t> {
    let c_exe = CString::new(self_exe.to_string_lossy().as_bytes()).ok()?;
    let a0 = c_exe.clone();
    let a1 = CString::new("--ble-daemon").unwrap();
    let a2 = CString::new(".").unwrap();
    let argv = [a0.as_ptr(), a1.as_ptr(), a2.as_ptr(), std::ptr::null()];

    let parent = unsafe { libc::getpid() };
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return None;
    }
    if pid == 0 {
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 || libc::getppid() != parent
            {
                libc::_exit(126);
            }
            let cnull = CString::new("/dev/null").unwrap();
            let nfd = libc::open(cnull.as_ptr(), libc::O_RDONLY);
            if nfd >= 0 {
                libc::dup2(nfd, 0);
                libc::close(nfd);
            }
            let clog = CString::new("engine.log").unwrap();
            let lfd = libc::open(
                clog.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_APPEND,
                0o600,
            );
            if lfd >= 0 {
                libc::dup2(lfd, 1);
                libc::dup2(lfd, 2);
                libc::close(lfd);
            }
            libc::execv(c_exe.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }
    Some(pid)
}

/// The CC1101 + NFC Cap bridge (`panel --cap-bridge . ENGINE_PID`). It puts
/// itself in a session of its own, out of reach of czctl's group `SIGSTOP`, and
/// takes `SIGTERM` (not `SIGKILL`) when the panel dies, so it can always put
/// the radio to sleep first.
fn spawn_cap_bridge_child(self_exe: &Path, engine_pid: libc::pid_t) -> Option<libc::pid_t> {
    let c_exe = CString::new(self_exe.to_string_lossy().as_bytes()).ok()?;
    let a1 = CString::new("--cap-bridge").unwrap();
    let a2 = CString::new(".").unwrap();
    let a3 = CString::new(engine_pid.to_string()).unwrap();
    let argv = [
        c_exe.as_ptr(),
        a1.as_ptr(),
        a2.as_ptr(),
        a3.as_ptr(),
        std::ptr::null(),
    ];

    let parent = unsafe { libc::getpid() };
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return None;
    }
    if pid == 0 {
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 || libc::getppid() != parent
            {
                libc::_exit(126);
            }
            let cnull = CString::new("/dev/null").unwrap();
            let nfd = libc::open(cnull.as_ptr(), libc::O_RDONLY);
            if nfd >= 0 {
                libc::dup2(nfd, 0);
                libc::close(nfd);
            }
            let clog = CString::new("engine.log").unwrap();
            let lfd = libc::open(
                clog.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_APPEND,
                0o600,
            );
            if lfd >= 0 {
                libc::dup2(lfd, 1);
                libc::dup2(lfd, 2);
                libc::close(lfd);
            }
            libc::execv(c_exe.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }
    Some(pid)
}

fn ble_lazy_supervisor(self_exe: PathBuf, stop_fd: RawFd, child_slot: Arc<Mutex<libc::pid_t>>) {
    if env::var_os("CZ_UNLEASHED_NO_BLE").is_some() {
        return;
    }
    ble::write_ble_status(Path::new("."), "OFF");

    let wait_stop = |ms: i32| -> bool {
        let mut pfd = libc::pollfd {
            fd: stop_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
    };

    loop {
        if wait_stop(150) {
            break;
        }
        let Ok(mut sock) = UnixStream::connect("ble.sock") else {
            continue;
        };
        let _ = sock.write_all(b"hello cz-ble-watch\n");
        let sock_fd = std::os::unix::io::AsRawFd::as_raw_fd(&sock);
        let mut reader = BufReader::new(sock);
        let mut line = String::new();
        let mut want_daemon = false;

        loop {
            let mut pfds = [
                libc::pollfd {
                    fd: stop_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: sock_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                return;
            }
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let tr = line.trim();
                    if (tr.starts_with("adv ") && tr != "adv off")
                        || (tr.starts_with("beacon ") && tr != "beacon off")
                    {
                        want_daemon = true;
                        break;
                    }
                }
            }
        }
        drop(reader);

        if want_daemon {
            if let Some(pid) = spawn_ble_daemon_child(&self_exe) {
                *child_slot.lock().unwrap() = pid;
                loop {
                    let mut status: libc::c_int = 0;
                    let got = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
                    if got == pid || got < 0 {
                        break;
                    }
                    if wait_stop(250) {
                        return;
                    }
                }
                let mut slot = child_slot.lock().unwrap();
                if *slot == pid {
                    *slot = 0;
                }
            }
            ble::write_ble_status(Path::new("."), "OFF");
        }
    }
}

fn send_guest_line(fd: RawFd, line: &str) {
    let mut bytes = line.as_bytes();
    while !bytes.is_empty() {
        let r = unsafe { libc::write(fd, bytes.as_ptr() as *const _, bytes.len()) };
        if r < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if r <= 0 {
            QUITTING.store(true, Ordering::Relaxed);
            break;
        }
        bytes = &bytes[r as usize..];
    }
}

fn log_contains(path: &str, needle: &str) -> bool {
    fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

fn ask_to_end(pid: libc::pid_t) {
    if pid > 0 {
        unsafe {
            let _ = libc::kill(pid, libc::SIGCONT);
            let _ = libc::kill(pid, libc::SIGTERM);
        }
    }
}

fn wait_for_end(pid: libc::pid_t, timeout_ms: u32) -> i32 {
    if pid <= 0 {
        return 0;
    }
    let steps = timeout_ms / 2;
    for _ in 0..steps {
        let mut status: libc::c_int = 0;
        let got = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if got == pid {
            return if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                1
            };
        }
        if got < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return 1;
        }
        thread::sleep(Duration::from_millis(2));
    }
    unsafe {
        let _ = libc::kill(pid, libc::SIGKILL);
    }
    // Not for long: one in a transfer on a blocked i2c-1 ends seconds later.
    for _ in 0..50 {
        let mut status: libc::c_int = 0;
        if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } != 0 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    1
}

/// Interactive Wayland setup & GitHub Extra download/install UI when no firmware is
/// installed yet (or right after the user uninstalls firmware from Key 8 Info).
fn run_wayland_first_run_setup(
    wl_win: &mut WaylandWindow,
    fb: &mut Framebuffer,
    lcd_override: Option<usize>,
    ir_tx_node: &str,
    ir_rx_node: &str,
    notice: Option<&str>,
) -> Result<String, i32> {
    let mut hs = poll_host_status();
    let empty_panel = PanelState::default();

    let mut checking = true;
    let mut found: Option<ReleaseAsset> = None;
    let mut status_line = notice
        .map(str::to_string)
        .unwrap_or_else(|| "Checking DarkFlippers/unleashed-firmware...".to_string());
    let mut sub_line = "Fetching latest Extra (e) release metadata...".to_string();

    let (chk_tx, chk_rx) = mpsc::channel();
    {
        let tx_init = chk_tx.clone();
        thread::spawn(move || {
            let _ = tx_init.send(firmware::check_latest_extra_release());
        });
    }

    let mut dirty = true;
    loop {
        if QUITTING.load(Ordering::Relaxed) {
            return Err(0);
        }
        if checking {
            if let Ok(res) = chk_rx.try_recv() {
                checking = false;
                match res {
                    Ok(a) => {
                        status_line = if let Some(msg) = notice {
                            format!("{msg}  |  Available: {}", a.version_label)
                        } else {
                            format!(
                                "Available: {}  ({:.1} MiB)",
                                a.version_label,
                                (a.size as f64) / (1024.0 * 1024.0)
                            )
                        };
                        sub_line = a.asset_name.clone();
                        found = Some(a);
                    }
                    Err(e) => {
                        status_line = "GitHub check failed (check Wi-Fi/network)".to_string();
                        sub_line = e;
                    }
                }
                dirty = true;
            }
        }

        if dirty {
            let eff_lcd = lcd_override.unwrap_or_else(|| os_theme_to_lcd_mode(hs.os_theme));
            let ui = CzUiState {
                fw_badge: "setup",
                fw_full: "not installed",
                update_hint: "",
                can_trigger_upgrade: false,
                info_confirm: InfoConfirm::None,
                guest_fault: false,
                setup_card: SetupCard::PromptInstall {
                    status_line: &status_line,
                    sub_line: &sub_line,
                    can_install: found.is_some(),
                },
                paused: false,
                muted: false,
                ir_active: false,
                show_info: false,
                lcd_mode: eff_lcd,
                os_theme: hs.os_theme,
                pressed_slot: None,
                battery: hs.battery,
                charging: hs.charging,
                wifi_connected: hs.wifi_connected,
                wifi_quality: hs.wifi_quality,
                ethernet: hs.ethernet,
                ble_state: "OFF",
                cap_state: "",
                nfc_state: "",
                ir_tx_node,
                ir_rx_node,
            };
            fb.draw_cyberdeck(&empty_panel, &ui);
            let _ = wl_win.present(fb.as_bytes(), true);
            dirty = false;
        }

        let mut pfd = libc::pollfd {
            fd: wl_win.poll_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let _ = unsafe { libc::poll(&mut pfd, 1, if checking { 60 } else { 500 }) };
        if wl_win.pump().is_err() {
            return Err(1);
        }
        while let Some(ev) = wl_win.next_event() {
            match ev {
                WlEvent::Closed
                | WlEvent::Key {
                    action: InputAction::Softkey(0),
                    down: true,
                } => {
                    QUITTING.store(true, Ordering::Relaxed);
                    return Err(0);
                }
                WlEvent::Key {
                    action: InputAction::Dpad(4) | InputAction::Softkey(1),
                    down: true,
                } => {
                    if let Some(a) = found.take() {
                        let eff_lcd =
                            lcd_override.unwrap_or_else(|| os_theme_to_lcd_mode(hs.os_theme));
                        return execute_wayland_download_and_flash(
                            wl_win,
                            fb,
                            &mut hs,
                            eff_lcd,
                            ir_tx_node,
                            ir_rx_node,
                            Some(a),
                            false,
                        );
                    } else if !checking {
                        checking = true;
                        status_line = "Retrying GitHub release check...".to_string();
                        sub_line.clear();
                        let tx_retry = chk_tx.clone();
                        thread::spawn(move || {
                            let _ = tx_retry.send(firmware::check_latest_extra_release());
                        });
                        dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_wayland_download_and_flash(
    wl_win: &mut WaylandWindow,
    fb: &mut Framebuffer,
    hs: &mut CzHostStatus,
    lcd_mode: usize,
    ir_tx_node: &str,
    ir_rx_node: &str,
    opt_asset: Option<ReleaseAsset>,
    clean_wipe: bool,
) -> Result<String, i32> {
    let header = match (&opt_asset, clean_wipe) {
        (Some(a), true) => format!(
            "Factory Reset -> Unleashed {} ({:.1} MiB)",
            a.version_label,
            (a.size as f64) / (1024.0 * 1024.0)
        ),
        (Some(a), false) => format!(
            "Installing Unleashed Extra: {} ({:.1} MiB)",
            a.version_label,
            (a.size as f64) / (1024.0 * 1024.0)
        ),
        (None, true) => "Factory Reset -> Latest Unleashed Extra".to_string(),
        (None, false) => "Reinstalling Latest Unleashed Extra".to_string(),
    };
    let badge = opt_asset
        .as_ref()
        .map(|a| a.version_short.clone())
        .unwrap_or_else(|| "sync".to_string());
    let full_lbl = opt_asset
        .as_ref()
        .map(|a| a.version_label.clone())
        .unwrap_or_else(|| "unlshd-extra".to_string());
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let (prog_tx, prog_rx) = mpsc::channel::<Result<InstallProgress, Result<String, String>>>();

    thread::Builder::new()
        .name("cz-updater".into())
        .spawn(move || {
            let asset = match opt_asset {
                Some(a) => a,
                None => {
                    let _ = prog_tx.send(Ok(InstallProgress {
                        title: "Checking DarkFlippers/unleashed-firmware...".to_string(),
                        detail: "Querying latest Extra release on GitHub...".to_string(),
                        percent: 3,
                    }));
                    match firmware::check_latest_extra_release() {
                        Ok(a) => a,
                        Err(e) => {
                            let _ = prog_tx.send(Err(Err(e)));
                            return;
                        }
                    }
                }
            };
            if cancel_worker.load(Ordering::Relaxed) {
                let _ = prog_tx.send(Err(Err("Canceled by user".to_string())));
                return;
            }
            let part = PathBuf::from(".download.tgz.part");
            let tx1 = prog_tx.clone();
            if let Err(e) = firmware::download_release_asset(&asset, &part, &cancel_worker, |p| {
                let _ = tx1.send(Ok(p));
            }) {
                if !cancel_worker.load(Ordering::Relaxed) {
                    let _ = fs::remove_file(&part);
                }
                let _ = prog_tx.send(Err(Err(e)));
                return;
            }
            let tx2 = prog_tx.clone();
            let res = firmware::install_update_tgz_opts(&part, Path::new("."), clean_wipe, |p| {
                let _ = tx2.send(Ok(p));
            });
            let _ = fs::remove_file(&part);
            let _ = prog_tx.send(Err(res));
        })
        .ok();

    let empty_panel = PanelState::default();
    let mut cur_prog = InstallProgress {
        title: format!("Connecting to GitHub ({})...", full_lbl),
        detail: "Starting HTTPS stream...".to_string(),
        percent: 0,
    };
    let mut dirty = true;
    let mut last_hs = Instant::now();

    loop {
        if QUITTING.load(Ordering::Relaxed) {
            cancel.store(true, Ordering::Relaxed);
            return Err(0);
        }
        while let Ok(msg) = prog_rx.try_recv() {
            match msg {
                Ok(p) => {
                    cur_prog = p;
                    dirty = true;
                }
                Err(Ok(installed_ver)) => {
                    return Ok(installed_ver);
                }
                Err(Err(err_msg)) => {
                    eprintln!("cz-unleashed: firmware install error: {err_msg}");
                    cur_prog = InstallProgress {
                        title: "Firmware action canceled / failed".to_string(),
                        detail: err_msg,
                        percent: 0,
                    };
                    let ui = CzUiState {
                        fw_badge: &badge,
                        fw_full: &full_lbl,
                        update_hint: "",
                        can_trigger_upgrade: false,
                        info_confirm: InfoConfirm::None,
                        guest_fault: false,
                        setup_card: SetupCard::Progress {
                            header: "Firmware Manager Notice",
                            title: &cur_prog.title,
                            detail: &cur_prog.detail,
                            percent: 0,
                            clean_wipe,
                        },
                        paused: false,
                        muted: false,
                        ir_active: false,
                        show_info: false,
                        lcd_mode,
                        os_theme: hs.os_theme,
                        pressed_slot: None,
                        battery: hs.battery,
                        charging: hs.charging,
                        wifi_connected: hs.wifi_connected,
                        wifi_quality: hs.wifi_quality,
                        ethernet: hs.ethernet,
                        ble_state: "OFF",
                        cap_state: "",
                        nfc_state: "",
                        ir_tx_node,
                        ir_rx_node,
                    };
                    fb.draw_cyberdeck(&empty_panel, &ui);
                    let _ = wl_win.present(fb.as_bytes(), true);
                    thread::sleep(Duration::from_millis(1600));
                    return Err(2);
                }
            }
        }

        if last_hs.elapsed() >= Duration::from_secs(4) {
            *hs = poll_host_status();
            last_hs = Instant::now();
            dirty = true;
        }

        if dirty {
            let ui = CzUiState {
                fw_badge: &badge,
                fw_full: &full_lbl,
                update_hint: "",
                can_trigger_upgrade: false,
                info_confirm: InfoConfirm::None,
                guest_fault: false,
                setup_card: SetupCard::Progress {
                    header: &header,
                    title: &cur_prog.title,
                    detail: &cur_prog.detail,
                    percent: cur_prog.percent,
                    clean_wipe,
                },
                paused: false,
                muted: false,
                ir_active: false,
                show_info: false,
                lcd_mode,
                os_theme: hs.os_theme,
                pressed_slot: None,
                battery: hs.battery,
                charging: hs.charging,
                wifi_connected: hs.wifi_connected,
                wifi_quality: hs.wifi_quality,
                ethernet: hs.ethernet,
                ble_state: "OFF",
                cap_state: "",
                nfc_state: "",
                ir_tx_node,
                ir_rx_node,
            };
            fb.draw_cyberdeck(&empty_panel, &ui);
            let _ = wl_win.present(fb.as_bytes(), true);
            dirty = false;
        }

        let mut pfd = libc::pollfd {
            fd: wl_win.poll_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let _ = unsafe { libc::poll(&mut pfd, 1, 35) };
        if wl_win.pump().is_err() {
            cancel.store(true, Ordering::Relaxed);
            return Err(1);
        }
        while let Some(ev) = wl_win.next_event() {
            match ev {
                WlEvent::Closed => {
                    cancel.store(true, Ordering::Relaxed);
                    QUITTING.store(true, Ordering::Relaxed);
                    return Err(0);
                }
                WlEvent::Key {
                    action: InputAction::Softkey(0) | InputAction::Dpad(5),
                    down: true,
                } => {
                    cancel.store(true, Ordering::Relaxed);
                    return Err(2);
                }
                _ => {}
            }
        }
    }
}

enum SessionOutcome {
    Exit(i32),
    Reinstall {
        asset: Option<ReleaseAsset>,
        clean_wipe: bool,
    },
    UninstallFirmware,
}

fn run_panel_supervisor(qemu_exe: &Path, self_exe: &Path, smoke_test: bool) -> i32 {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(
            libc::SIGTERM,
            on_quit_sig as *const () as libc::sighandler_t,
        );
        libc::signal(libc::SIGINT, on_quit_sig as *const () as libc::sighandler_t);
        libc::signal(
            libc::SIGCONT,
            on_resume_sig as *const () as libc::sighandler_t,
        );
    }

    let (ir_tx_node, ir_rx_node) = ir::discover_nodes(!smoke_test);
    if !ir_tx_node.is_empty() || !ir_rx_node.is_empty() {
        eprintln!(
            "cz-unleashed: IR nodes tx={} rx={}",
            if ir_tx_node.is_empty() {
                "none"
            } else {
                &ir_tx_node
            },
            if ir_rx_node.is_empty() {
                "none"
            } else {
                &ir_rx_node
            }
        );
    }

    if !smoke_test {
        let _ = fs::remove_file("display.ready");
    }

    let mut wl_win = if smoke_test {
        None
    } else {
        match WaylandWindow::connect() {
            Ok(w) => Some(w),
            Err(e) => {
                eprintln!("cz-unleashed: Wayland connection failed: {e}");
                return 1;
            }
        }
    };

    let mut lcd_override = if smoke_test {
        None
    } else {
        load_lcd_override()
    };
    let mut fb = Framebuffer::default();

    let mut setup_notice: Option<String> = None;

    // Unified lifecycle loop: first-run setup -> VM session -> hot update / reinstall / reset / uninstall!
    loop {
        while !firmware::profile_has_images(Path::new(".")) {
            if let Some(w) = wl_win.as_mut() {
                match run_wayland_first_run_setup(
                    w,
                    &mut fb,
                    lcd_override,
                    &ir_tx_node,
                    &ir_rx_node,
                    setup_notice.as_deref(),
                ) {
                    Ok(_) => {
                        setup_notice = None;
                        break;
                    }
                    Err(2) => continue, // canceled download or transient error -> back to setup prompt
                    Err(code) => return code,
                }
            } else {
                // Headless smoke-test without pre-provisioned images: download latest via CLI flow
                if let Err(e) = (|| -> Result<(), String> {
                    let asset = firmware::check_latest_extra_release()?;
                    let part = PathBuf::from(".download.tgz.part");
                    let cancel = AtomicBool::new(false);
                    firmware::download_release_asset(&asset, &part, &cancel, |_| {})?;
                    let res = firmware::install_update_tgz(&part, Path::new("."), |_| {});
                    let _ = fs::remove_file(&part);
                    res.map(|_| ())
                })() {
                    eprintln!("cz-unleashed: headless firmware download failed: {e}");
                    return 1;
                }
                break;
            }
        }

        match run_single_vm_session(
            qemu_exe,
            self_exe,
            smoke_test,
            &mut wl_win,
            &mut fb,
            &mut lcd_override,
            &ir_tx_node,
            &ir_rx_node,
        ) {
            SessionOutcome::Exit(code) => return code,
            SessionOutcome::Reinstall { asset, clean_wipe } => {
                if let Some(w) = wl_win.as_mut() {
                    let mut hs = poll_host_status();
                    let eff_lcd = lcd_override.unwrap_or_else(|| os_theme_to_lcd_mode(hs.os_theme));
                    let _ = execute_wayland_download_and_flash(
                        w,
                        &mut fb,
                        &mut hs,
                        eff_lcd,
                        &ir_tx_node,
                        &ir_rx_node,
                        asset,
                        clean_wipe,
                    );
                    if QUITTING.load(Ordering::Relaxed) {
                        return 0;
                    }
                    for name in ["uart.log", "engine.log"] {
                        if Path::new(name).exists() {
                            let _ = fs::rename(name, format!("{name}.prev"));
                        }
                    }
                } else {
                    return 0;
                }
            }
            SessionOutcome::UninstallFirmware => {
                match firmware::uninstall_firmware(Path::new(".")) {
                    Ok(freed) => {
                        setup_notice = Some(format!(
                            "Uninstalled firmware (freed {:.0} MiB)",
                            (freed as f64) / (1024.0 * 1024.0)
                        ));
                    }
                    Err(e) => {
                        eprintln!("cz-unleashed: uninstall error: {e}");
                        setup_notice = Some(format!("Uninstall error: {e}"));
                    }
                }
                if QUITTING.load(Ordering::Relaxed) || wl_win.is_none() {
                    return 0;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_single_vm_session(
    qemu_exe: &Path,
    self_exe: &Path,
    smoke_test: bool,
    wl_win: &mut Option<WaylandWindow>,
    fb: &mut Framebuffer,
    lcd_override: &mut Option<usize>,
    ir_tx_node: &str,
    ir_rx_node: &str,
) -> SessionOutcome {
    PAUSED_FLAG.store(false, Ordering::Relaxed);
    let fw_full =
        firmware::read_installed_version(Path::new(".")).unwrap_or_else(|| "unlshd-f7".to_string());
    let fw_badge = firmware::short_version_badge(&fw_full);

    let Some((stop_r, stop_w)) = make_pipe(false, false) else {
        return SessionOutcome::Exit(1);
    };
    let Some((ui_wake_r, ui_wake_w)) = make_pipe(true, true) else {
        return SessionOutcome::Exit(1);
    };
    let Some((hw_wake_r, hw_wake_w)) = make_pipe(true, true) else {
        return SessionOutcome::Exit(1);
    };
    let Some((usb_wake_r, usb_wake_w)) = make_pipe(true, true) else {
        return SessionOutcome::Exit(1);
    };

    let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if inotify_fd >= 0 {
        let cdot = CString::new(".").unwrap();
        unsafe {
            let _ = libc::inotify_add_watch(
                inotify_fd,
                cdot.as_ptr(),
                libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_DELETE,
            );
        }
    }

    let (engine_pid, input_fd, output_fd) = match launch_qemu(qemu_exe) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cz-unleashed: launch failed: {e}");
            return SessionOutcome::Exit(1);
        }
    };

    let cap_wanted =
        !smoke_test && env::var_os("CZ_UNLEASHED_NO_CAP").is_none() && cap::spi_nodes_present();
    let cap_bridge_pid = Arc::new(AtomicI32::new(if cap_wanted {
        spawn_cap_bridge_child(self_exe, engine_pid).unwrap_or(0)
    } else {
        0
    }));

    let audio = Arc::new(PiezoEngine::new(smoke_test));
    let boot_instant = Instant::now();
    let ir_flash_until_ms = Arc::new(AtomicU64::new(0));
    let now_ms = || boot_instant.elapsed().as_millis() as u64;

    let shared = Arc::new(Mutex::new(SharedState {
        panel: PanelState::default(),
        visual_dirty: true,
        disconnected: false,
        host_status: CzHostStatus {
            os_theme: load_os_theme(),
            ..Default::default()
        },
        pending_ir_file: String::new(),
        queued_ir_seq: 0,
        handled_ir_seq: 0,
    }));

    let reader_handle = {
        let st = Arc::clone(&shared);
        let aud = Arc::clone(&audio);
        let ir_fl = Arc::clone(&ir_flash_until_ms);
        let start_t = boot_instant;
        thread::Builder::new()
            .name("cz-lcd".into())
            .spawn(move || {
                let file = unsafe { fs::File::from_raw_fd(output_fd) };
                let reader = BufReader::new(file);
                let mut local = PanelState::default();
                let mut last_freq = 0u32;
                let mut last_duty = 0u32;
                let mut last_ir_seq = 0u32;
                let mut last_usb_att = false;
                let mut last_usb_dev = String::new();
                let mut watches_sent = false;

                for line_res in reader.lines() {
                    let Ok(raw) = line_res else { break };
                    let line = raw.trim_end_matches(['\r', '\n']);
                    let (accepted, vis_changed) = consume(&mut local, line);
                    if !accepted {
                        continue;
                    }
                    if local.hello && !watches_sent {
                        watches_sent = true;
                        send_guest_line(
                            input_fd,
                            "watch /machine/ir tx\n\
                             watch /machine/soc/usb attached\n\
                             watch /machine/soc/usb device\n",
                        );
                        ping_fd(hw_wake_w);
                        ping_fd(usb_wake_w);
                    }
                    if local.speaker_freq_mhz != last_freq || local.speaker_duty_ppm != last_duty {
                        last_freq = local.speaker_freq_mhz;
                        last_duty = local.speaker_duty_ppm;
                        aud.set_tone(last_freq, last_duty);
                    }
                    let mut wake_hw = false;
                    if local.ir_tx_seq != last_ir_seq {
                        last_ir_seq = local.ir_tx_seq;
                        ir_fl.store(
                            start_t.elapsed().as_millis() as u64 + 550,
                            Ordering::Relaxed,
                        );
                        wake_hw = true;
                    }
                    let mut wake_usb = false;
                    if local.usb_attached != last_usb_att || local.usb_dev != last_usb_dev {
                        last_usb_att = local.usb_attached;
                        last_usb_dev = local.usb_dev.clone();
                        wake_usb = true;
                    }

                    let should_ping_ui = {
                        let mut g = st.lock().unwrap();
                        if wake_hw {
                            g.pending_ir_file = local.ir_tx.clone();
                            g.queued_ir_seq = last_ir_seq;
                        }
                        let was_dirty = g.visual_dirty;
                        g.panel = local.clone();
                        if vis_changed || wake_hw {
                            g.visual_dirty = true;
                        }
                        (vis_changed || wake_hw) && !was_dirty
                    };
                    if wake_hw {
                        ping_fd(hw_wake_w);
                    }
                    if wake_usb {
                        ping_fd(usb_wake_w);
                    }
                    if should_ping_ui {
                        ping_fd(ui_wake_w);
                    }
                }

                let mut g = st.lock().unwrap();
                g.disconnected = true;
                g.visual_dirty = true;
                ping_fd(ui_wake_w);
            })
            .ok()
    };

    let hw_handle = {
        let st = Arc::clone(&shared);
        let ir_tx_dev = ir_tx_node.to_string();
        let cap_pid = Arc::clone(&cap_bridge_pid);
        let cap_exe = self_exe.to_path_buf();
        thread::Builder::new()
            .name("cz-hw".into())
            .spawn(move || {
                let mut last_bat = Instant::now() - Duration::from_secs(60);
                let mut last_status = Instant::now() - Duration::from_secs(60);
                let mut bat_synced_once = false;
                let mut force_status = true;
                let mut cap_respawns = 0u32;
                let mut cap_died_at: Option<Instant> = None;

                loop {
                    if !PAUSED_FLAG.load(Ordering::Relaxed)
                        && (force_status || last_status.elapsed() >= Duration::from_secs(5))
                    {
                        let fresh = poll_host_status();
                        last_status = Instant::now();
                        force_status = false;
                        let mut g = st.lock().unwrap();
                        if fresh != g.host_status {
                            g.host_status = fresh;
                            g.visual_dirty = true;
                            ping_fd(ui_wake_w);
                        }
                    }

                    let mut pfds = [
                        libc::pollfd {
                            fd: stop_r,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: hw_wake_r,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 5000) };
                    if rc < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                        break;
                    }
                    if (pfds[1].revents & libc::POLLIN) != 0 {
                        drain_fd(hw_wake_r);
                        force_status = true;
                    }

                    // The Cap bridge ended on its own (a crash, a kill): bring it
                    // back a few seconds later, a few times at most.
                    let pid = cap_pid.load(Ordering::Relaxed);
                    if pid > 0 {
                        let mut status: libc::c_int = 0;
                        if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == pid {
                            eprintln!("cz-unleashed: Cap bridge exited (status {status})");
                            cap_pid.store(0, Ordering::Relaxed);
                            cap_died_at = Some(Instant::now());
                        }
                    } else if let Some(t) = cap_died_at {
                        if cap_respawns < 5
                            && t.elapsed() >= Duration::from_secs(2)
                            && !QUITTING.load(Ordering::Relaxed)
                        {
                            cap_respawns += 1;
                            cap_died_at = None;
                            if let Some(p) = spawn_cap_bridge_child(&cap_exe, engine_pid) {
                                cap_pid.store(p, Ordering::Relaxed);
                            }
                        }
                    }

                    if PAUSED_FLAG.load(Ordering::Relaxed) {
                        continue;
                    }

                    let (guest_ready, ir_file) = {
                        let mut g = st.lock().unwrap();
                        let ir_f = if g.queued_ir_seq != g.handled_ir_seq {
                            g.handled_ir_seq = g.queued_ir_seq;
                            Some(g.pending_ir_file.clone())
                        } else {
                            None
                        };
                        (g.panel.hello, ir_f)
                    };

                    if let Some(f) = ir_file.filter(|s| !s.is_empty()) {
                        let _ = ir::transmit_flipper_file(&ir_tx_dev, &f);
                    }

                    if guest_ready
                        && (!bat_synced_once || last_bat.elapsed() >= Duration::from_secs(15))
                    {
                        if let Some(bat) = battery_read_host() {
                            let cmds = battery_format_hmp(&bat);
                            if hmp_exec_lines(Path::new("monitor.sock"), &cmds) {
                                bat_synced_once = true;
                                last_bat = Instant::now();
                            }
                        }
                    }
                }
            })
            .ok()
    };

    let usb_handle = {
        let st = Arc::clone(&shared);
        thread::Builder::new()
            .name("cz-usb".into())
            .spawn(move || loop {
                let mut pfds = [
                    libc::pollfd {
                        fd: stop_r,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: usb_wake_r,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 5000) };
                if rc < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                    break;
                }
                if (pfds[1].revents & libc::POLLIN) != 0 {
                    drain_fd(usb_wake_r);
                }
                if PAUSED_FLAG.load(Ordering::Relaxed) {
                    continue;
                }

                let (hello, cur_attached, dev_desc) = {
                    let g = st.lock().unwrap();
                    (g.panel.hello, g.panel.usb_attached, g.panel.usb_dev.clone())
                };
                if !hello {
                    continue;
                }

                let want = usb::should_attach();
                if want != cur_attached {
                    let cmd = format!(
                        "qom-set /machine/soc/usb attached {}\n",
                        if want { "true" } else { "false" }
                    );
                    if hmp_exec_lines(Path::new("monitor.sock"), &cmd) {
                        if let Some(bat) = battery_read_host() {
                            let _ = hmp_exec_lines(
                                Path::new("monitor.sock"),
                                &battery_format_hmp(&bat),
                            );
                        }
                    }
                    continue;
                }
                if !cur_attached {
                    continue;
                }
                if let Some(hid_out) = usb::hid_target_path() {
                    if dev_desc.contains("HID") {
                        usb::forward_hid_session(Path::new("usbip.sock"), &hid_out, stop_r);
                        continue;
                    }
                }
                if dev_desc.contains("CDC ACM") {
                    usb::relay_ttygs0_session(Path::new("usb.sock"), stop_r);
                }
            })
            .ok()
    };

    let ir_handle = if !smoke_test && !ir_rx_node.is_empty() {
        let rx_dev = ir_rx_node.to_string();
        let ir_fl = Arc::clone(&ir_flash_until_ms);
        let st = Arc::clone(&shared);
        let start_t = boot_instant;
        thread::Builder::new()
            .name("cz-ir-rx".into())
            .spawn(move || {
                ir::rx_capture_loop(
                    &rx_dev,
                    Path::new("monitor.sock"),
                    stop_r,
                    &PAUSED_FLAG,
                    || {
                        ir_fl.store(
                            start_t.elapsed().as_millis() as u64 + 550,
                            Ordering::Relaxed,
                        );
                        st.lock().unwrap().visual_dirty = true;
                        ping_fd(ui_wake_w);
                    },
                );
            })
            .ok()
    } else {
        None
    };

    let ble_child_pid = Arc::new(Mutex::new(0 as libc::pid_t));
    let ble_handle = if !smoke_test {
        let exe_p = self_exe.to_path_buf();
        let slot = Arc::clone(&ble_child_pid);
        thread::Builder::new()
            .name("cz-ble-watch".into())
            .spawn(move || ble_lazy_supervisor(exe_p, stop_r, slot))
            .ok()
    } else {
        None
    };

    send_guest_line(input_fd, "hello Cyberdeck\n");

    let hosted = env::var_os("FLIPCTL_HOSTED").is_some();
    let mut ble_status = String::from("OFF");
    let mut cap_status = String::new();
    let mut nfc_status = String::new();
    let mut keys_down = [false; 6];
    let key_names = ["up", "down", "left", "right", "ok", "back"];

    let mut set_button = |idx: usize, down: bool| {
        if keys_down[idx] != down {
            keys_down[idx] = down;
            let verb = if down { "press" } else { "release" };
            send_guest_line(input_fd, &format!("{verb} {}\n", key_names[idx]));
        }
    };

    let mut held_slot: Option<usize> = None;
    let mut flash_slot: Option<usize> = None;
    let mut last_shown_slot: Option<usize> = None;
    let mut flash_until_ms: u64 = 0;
    let mut manual_pause = false;
    let mut away = false;
    let mut paused = false;
    let mut show_info = false;
    let mut muted = false;
    let mut last_ir_badge = false;
    let mut deferred = false;
    let mut dirty = true;

    // Background GitHub update checker & Firmware Manager state for Key 8 Info modal
    let mut update_hint = String::new();
    let mut checking_update = false;
    let mut auto_checked_github = false;
    let mut latest_release: Option<ReleaseAsset> = None;
    let mut upgrade_available = false;
    let mut info_confirm = InfoConfirm::None;
    let mut guest_fault = false;
    let mut requested_outcome: Option<SessionOutcome> = None;
    let (upd_tx, upd_rx) = mpsc::channel::<Result<ReleaseAsset, String>>();

    let mut panel = PanelState::default();
    let mut smoke_step = 0usize;
    let mut step_time_ms = 0u64;
    let mut before_frames = 0u32;
    let mut was_lcd = [0u8; 1024];
    let mut pending_test_events: Vec<WlEvent> = Vec::new();
    let mut result = 0i32;

    while !QUITTING.load(Ordering::Relaxed) && requested_outcome.is_none() {
        if checking_update {
            if let Ok(res) = upd_rx.try_recv() {
                checking_update = false;
                match res {
                    Ok(asset) => {
                        if asset.version_label != fw_full {
                            update_hint = format!("{} available", asset.version_label);
                            upgrade_available = true;
                        } else {
                            update_hint = "Up to date".to_string();
                            upgrade_available = false;
                        }
                        latest_release = Some(asset);
                    }
                    Err(_) => {
                        update_hint = "GitHub unreachable".to_string();
                        upgrade_available = false;
                    }
                }
                dirty = true;
            }
        }

        let cur_ms = now_ms();
        let ir_rem = ir_flash_until_ms
            .load(Ordering::Relaxed)
            .saturating_sub(cur_ms);
        let flash_rem = if flash_slot.is_some() {
            flash_until_ms.saturating_sub(cur_ms)
        } else {
            0
        };

        let timeout_ms: i32 = if dirty || !pending_test_events.is_empty() {
            0
        } else if deferred {
            16
        } else if smoke_test {
            25
        } else if flash_rem > 0 {
            (flash_rem as i32).clamp(1, 120)
        } else if ir_rem > 0 {
            (ir_rem as i32).clamp(1, 200)
        } else if !panel.hello && !guest_fault {
            (20_050u64.saturating_sub(cur_ms) as i32).clamp(50, 1000)
        } else {
            -1
        };

        if timeout_ms != 0 {
            let wl_fd = wl_win.as_ref().map_or(-1, |w| w.poll_fd());
            let mut pfds = [
                libc::pollfd {
                    fd: ui_wake_r,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wl_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: inotify_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let _ = unsafe { libc::poll(pfds.as_mut_ptr(), 3, timeout_ms) };
            if (pfds[0].revents & libc::POLLIN) != 0 {
                drain_fd(ui_wake_r);
            }
            if inotify_fd >= 0 && (pfds[2].revents & libc::POLLIN) != 0 {
                drain_fd(inotify_fd);
                ping_fd(usb_wake_w);
                if let Ok(raw) = fs::read_to_string("ble.status") {
                    let tr = raw.trim();
                    let next = if tr.is_empty() { "OFF" } else { tr };
                    if next != ble_status {
                        ble_status = next.to_string();
                        dirty = true;
                    }
                } else if ble_status != "OFF" {
                    ble_status = "OFF".to_string();
                    dirty = true;
                }
                let next_cap = fs::read_to_string("cap.status")
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                if next_cap != cap_status {
                    cap_status = next_cap;
                    dirty = true;
                }
                let next_nfc = fs::read_to_string("nfc.status")
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                if next_nfc != nfc_status {
                    nfc_status = next_nfc;
                    dirty = true;
                }
            }
        } else {
            drain_fd(ui_wake_r);
        }

        if let Some(w) = wl_win.as_mut() {
            if w.pump().is_err() {
                eprintln!("cz-unleashed: compositor disconnected");
                result = 1;
                break;
            }
            while let Some(ev) = w.next_event() {
                pending_test_events.push(ev);
            }
        }

        for ev in pending_test_events.drain(..) {
            match ev {
                WlEvent::Closed => {
                    QUITTING.store(true, Ordering::Relaxed);
                }
                WlEvent::FocusLost => {
                    if !smoke_test {
                        for i in 0..6 {
                            set_button(i, false);
                        }
                        held_slot = None;
                        away = !hosted;
                        dirty = true;
                    }
                }
                WlEvent::FocusGained => {
                    if !smoke_test {
                        away = false;
                        ping_fd(hw_wake_w);
                        dirty = true;
                    }
                }
                WlEvent::Key { action, down } => match action {
                    InputAction::Softkey(slot) => {
                        if down {
                            held_slot = Some(slot);
                            flash_slot = Some(slot);
                            flash_until_ms = now_ms() + 110;
                            dirty = true;
                            if show_info {
                                match info_confirm {
                                    InfoConfirm::None => match slot {
                                        0 => QUITTING.store(true, Ordering::Relaxed),
                                        1 => {
                                            if upgrade_available {
                                                requested_outcome =
                                                    Some(SessionOutcome::Reinstall {
                                                        asset: latest_release.take(),
                                                        clean_wipe: false,
                                                    });
                                            } else {
                                                info_confirm = InfoConfirm::ReinstallKeepData;
                                            }
                                        }
                                        2 => {
                                            info_confirm = InfoConfirm::FactoryReset;
                                        }
                                        3 => {
                                            info_confirm = InfoConfirm::Uninstall;
                                        }
                                        4 => {
                                            show_info = false;
                                            info_confirm = InfoConfirm::None;
                                        }
                                        _ => {}
                                    },
                                    InfoConfirm::ReinstallKeepData => match slot {
                                        1 => {
                                            requested_outcome = Some(SessionOutcome::Reinstall {
                                                asset: latest_release.take(),
                                                clean_wipe: false,
                                            });
                                        }
                                        0 | 4 => info_confirm = InfoConfirm::None,
                                        _ => {}
                                    },
                                    InfoConfirm::FactoryReset => match slot {
                                        2 => {
                                            requested_outcome = Some(SessionOutcome::Reinstall {
                                                asset: latest_release.take(),
                                                clean_wipe: true,
                                            });
                                        }
                                        0 | 4 => info_confirm = InfoConfirm::None,
                                        _ => {}
                                    },
                                    InfoConfirm::Uninstall => match slot {
                                        3 => {
                                            requested_outcome =
                                                Some(SessionOutcome::UninstallFirmware);
                                        }
                                        0 | 4 => info_confirm = InfoConfirm::None,
                                        _ => {}
                                    },
                                }
                            } else {
                                match slot {
                                    0 => QUITTING.store(true, Ordering::Relaxed),
                                    1 => {
                                        let cur_os = shared.lock().unwrap().host_status.os_theme;
                                        let default_lcd = os_theme_to_lcd_mode(cur_os);
                                        let cur_lcd = lcd_override.unwrap_or(default_lcd);
                                        let next_lcd = (cur_lcd + 1) % crate::assets::CZ_LCD_MODES;
                                        *lcd_override = if next_lcd == default_lcd {
                                            None
                                        } else {
                                            Some(next_lcd)
                                        };
                                        if !smoke_test {
                                            save_lcd_override(*lcd_override);
                                        }
                                    }
                                    2 => {
                                        if !guest_fault && !panel.halted {
                                            for i in 0..6 {
                                                set_button(i, false);
                                            }
                                            manual_pause = !manual_pause;
                                        }
                                    }
                                    3 => {
                                        muted = audio.toggle_mute();
                                    }
                                    4 => {
                                        for i in 0..6 {
                                            set_button(i, false);
                                        }
                                        show_info = true;
                                        info_confirm = InfoConfirm::None;
                                        if !smoke_test && !auto_checked_github && !checking_update {
                                            auto_checked_github = true;
                                            checking_update = true;
                                            update_hint = "Checking GitHub...".to_string();
                                            let tx_c = upd_tx.clone();
                                            let wake_w = ui_wake_w;
                                            thread::spawn(move || {
                                                let _ = tx_c
                                                    .send(firmware::check_latest_extra_release());
                                                ping_fd(wake_w);
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else if held_slot == Some(slot) {
                            held_slot = None;
                            dirty = true;
                        }
                    }
                    InputAction::Dpad(idx) => {
                        if show_info {
                            if down && idx == 5 {
                                if info_confirm != InfoConfirm::None {
                                    info_confirm = InfoConfirm::None;
                                } else {
                                    show_info = false;
                                }
                                dirty = true;
                            } else if down && idx == 4 {
                                match info_confirm {
                                    InfoConfirm::ReinstallKeepData => {
                                        requested_outcome = Some(SessionOutcome::Reinstall {
                                            asset: latest_release.take(),
                                            clean_wipe: false,
                                        });
                                    }
                                    InfoConfirm::FactoryReset => {
                                        requested_outcome = Some(SessionOutcome::Reinstall {
                                            asset: latest_release.take(),
                                            clean_wipe: true,
                                        });
                                    }
                                    InfoConfirm::Uninstall => {
                                        requested_outcome = Some(SessionOutcome::UninstallFirmware);
                                    }
                                    InfoConfirm::None => {
                                        if upgrade_available {
                                            requested_outcome = Some(SessionOutcome::Reinstall {
                                                asset: latest_release.take(),
                                                clean_wipe: false,
                                            });
                                        } else if !checking_update {
                                            checking_update = true;
                                            update_hint = "Checking GitHub...".to_string();
                                            dirty = true;
                                            let tx_c = upd_tx.clone();
                                            let wake_w = ui_wake_w;
                                            thread::spawn(move || {
                                                let _ = tx_c
                                                    .send(firmware::check_latest_extra_release());
                                                ping_fd(wake_w);
                                            });
                                        }
                                    }
                                }
                            }
                        } else if !manual_pause && !away && !guest_fault && !panel.halted {
                            set_button(idx, down);
                        }
                    }
                },
            }
        }

        if requested_outcome.is_some() {
            break;
        }

        if RESUMED.swap(false, Ordering::Relaxed) {
            if paused {
                unsafe {
                    let _ = libc::kill(engine_pid, libc::SIGSTOP);
                }
                audio.set_paused(true);
            } else {
                audio.set_paused(false);
                ping_fd(hw_wake_w);
                ping_fd(usb_wake_w);
            }
        }

        let want_paused = manual_pause || away || guest_fault;
        if paused != want_paused {
            paused = want_paused;
            PAUSED_FLAG.store(paused, Ordering::Relaxed);
            audio.set_paused(paused);
            unsafe {
                let _ = libc::kill(
                    engine_pid,
                    if paused { libc::SIGSTOP } else { libc::SIGCONT },
                );
            }
            if !paused {
                ping_fd(hw_wake_w);
                ping_fd(usb_wake_w);
            }
            dirty = true;
        }

        let (ended, hs) = {
            let mut g = shared.lock().unwrap();
            if g.visual_dirty {
                panel = g.panel.clone();
                g.visual_dirty = false;
                dirty = true;
            } else {
                panel.frames = g.panel.frames;
            }
            (g.disconnected, g.host_status)
        };

        if ended {
            if panel.off {
                break;
            }
            if smoke_test {
                eprintln!("Engine disconnected. See engine.log and uart.log.");
                result = 1;
                break;
            }
            if !guest_fault {
                eprintln!("Engine disconnected unexpectedly; keeping recovery UI open (Key 8).");
                guest_fault = true;
                dirty = true;
            }
        }

        let cur_ms = now_ms();
        let show_ir = ir_flash_until_ms.load(Ordering::Relaxed) > cur_ms;
        if show_ir != last_ir_badge {
            last_ir_badge = show_ir;
            dirty = true;
        }
        if flash_slot.is_some() && cur_ms >= flash_until_ms {
            flash_slot = None;
        }
        let shown_slot = held_slot.or(flash_slot);
        if shown_slot != last_shown_slot {
            last_shown_slot = shown_slot;
            dirty = true;
        }
        if deferred {
            dirty = true;
        }

        if dirty {
            let eff_lcd = lcd_override.unwrap_or_else(|| os_theme_to_lcd_mode(hs.os_theme));
            let ui = CzUiState {
                fw_badge: &fw_badge,
                fw_full: &fw_full,
                update_hint: &update_hint,
                can_trigger_upgrade: upgrade_available,
                info_confirm,
                guest_fault,
                setup_card: SetupCard::None,
                paused: manual_pause || away,
                muted,
                ir_active: show_ir,
                show_info,
                lcd_mode: eff_lcd,
                os_theme: hs.os_theme,
                pressed_slot: shown_slot,
                battery: hs.battery,
                charging: hs.charging,
                wifi_connected: hs.wifi_connected,
                wifi_quality: hs.wifi_quality,
                ethernet: hs.ethernet,
                ble_state: &ble_status,
                cap_state: &cap_status,
                nfc_state: &nfc_status,
                ir_tx_node,
                ir_rx_node,
            };
            fb.draw_cyberdeck(&panel, &ui);
            if let Some(w) = wl_win.as_mut() {
                match w.present(
                    fb.as_bytes(),
                    (panel.hello && panel.lit) || guest_fault || show_info,
                ) {
                    Ok(def) => deferred = def,
                    Err(e) => {
                        eprintln!("cz-unleashed: Wayland frame submission failed: {e}");
                        result = 1;
                        break;
                    }
                }
            }
            dirty = false;
        }

        let elapsed_ms = now_ms();
        if smoke_test
            && ((!panel.hello && elapsed_ms > 20_000) || elapsed_ms > 60_000 || panel.halted)
        {
            eprintln!("Boot timeout or firmware halt. Inspect engine.log and uart.log.");
            result = 1;
            break;
        }
        if !smoke_test && !panel.hello && !guest_fault && elapsed_ms > 20_000 {
            eprintln!("Firmware boot timeout (20s); keeping recovery UI open (Key 8).");
            guest_fault = true;
            dirty = true;
        }

        if !smoke_test {
            continue;
        }

        if smoke_step == 0
            && panel.hello
            && panel.lit
            && log_contains("uart.log", "Startup complete")
            && log_contains("uart.log", "card mounted")
            && log_contains("uart.log", "unlshd-")
        {
            smoke_step = 1;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 1 && elapsed_ms - step_time_ms > 2000 {
            let _ = fb.save_bmp(Path::new("desktop.bmp"));
            was_lcd = panel.lcd;
            before_frames = panel.frames;
            pending_test_events.push(WlEvent::Key {
                action: InputAction::Dpad(4),
                down: true,
            });
            smoke_step = 2;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 2 && elapsed_ms - step_time_ms > 110 {
            pending_test_events.push(WlEvent::Key {
                action: InputAction::Dpad(4),
                down: false,
            });
            smoke_step = 3;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 3
            && elapsed_ms - step_time_ms > 1300
            && panel.frames > before_frames
            && panel.lcd != was_lcd
        {
            let _ = fb.save_bmp(Path::new("menu.bmp"));
            was_lcd = panel.lcd;
            before_frames = panel.frames;
            pending_test_events.push(WlEvent::Key {
                action: InputAction::Dpad(1),
                down: true,
            });
            smoke_step = 4;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 4 && elapsed_ms - step_time_ms > 120 {
            pending_test_events.push(WlEvent::Key {
                action: InputAction::Dpad(1),
                down: false,
            });
            smoke_step = 5;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 5
            && elapsed_ms - step_time_ms > 580
            && panel.frames > before_frames
            && panel.lcd != was_lcd
        {
            let _ = fb.save_bmp(Path::new("selection.bmp"));
            was_lcd = panel.lcd;
            before_frames = panel.frames;
            pending_test_events.push(WlEvent::Key {
                action: InputAction::Dpad(5),
                down: true,
            });
            smoke_step = 6;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 6 && elapsed_ms - step_time_ms > 110 {
            pending_test_events.push(WlEvent::Key {
                action: InputAction::Dpad(5),
                down: false,
            });
            smoke_step = 7;
            step_time_ms = elapsed_ms;
        } else if smoke_step == 7
            && elapsed_ms - step_time_ms > 750
            && panel.frames > before_frames
            && panel.lcd != was_lcd
        {
            let _ = fb.save_bmp(Path::new("back.bmp"));
            result = if log_contains("uart.log", "[CRASH]") {
                1
            } else {
                0
            };
            println!(
                "Unleashed {}, SD mounted, {} LCD frames, sent OK/Down/Back.",
                fw_full, panel.frames
            );
            smoke_step = 8;
            break;
        }
    }

    if smoke_test && smoke_step != 8 {
        result = 1;
    }

    for i in 0..6 {
        if keys_down[i] {
            send_guest_line(input_fd, &format!("release {}\n", key_names[i]));
        }
    }

    ping_fd(stop_w);
    unsafe {
        libc::close(stop_w);
    }

    if let Some(h) = hw_handle {
        let _ = h.join();
    }
    if let Some(h) = usb_handle {
        let _ = h.join();
    }
    if let Some(h) = ir_handle {
        let _ = h.join();
    }
    // All at once: an engine that still runs would slow the others down.
    let bridge = cap_bridge_pid.swap(0, Ordering::Relaxed);
    let bpid = *ble_child_pid.lock().unwrap();
    for pid in [bridge, bpid, engine_pid] {
        ask_to_end(pid);
    }
    if cap_wanted && (bridge == 0 || wait_for_end(bridge, 1500) != 0) {
        cap::close_header_after_bridge();
    }
    let _ = wait_for_end(bpid, 1500);
    if let Some(h) = ble_handle {
        let _ = h.join();
    }

    drop(audio);
    if wait_for_end(engine_pid, 3000) != 0 && requested_outcome.is_none() {
        result = 1;
    }
    unsafe {
        libc::close(input_fd);
    }
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    unsafe {
        libc::close(stop_r);
        libc::close(ui_wake_r);
        libc::close(ui_wake_w);
        libc::close(hw_wake_r);
        libc::close(hw_wake_w);
        libc::close(usb_wake_r);
        libc::close(usb_wake_w);
        if inotify_fd >= 0 {
            libc::close(inotify_fd);
        }
    }
    for f in [
        "monitor.sock",
        "usb.sock",
        "usbip.sock",
        "ble.sock",
        "ble.status",
        "subghz.sock",
        "cap.status",
        "nfc.sock",
        "nfc.status",
    ] {
        let _ = fs::remove_file(f);
    }

    requested_outcome.unwrap_or(SessionOutcome::Exit(result))
}

fn main() {
    launcher::set_umask_077();
    let self_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("panel"));
    let here = self_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let args: Vec<String> = env::args().skip(1).collect();

    // 1. Internal BLE daemon worker (`panel --ble-daemon <dir>`)
    if args.len() == 2 && args[0] == "--ble-daemon" {
        std::process::exit(ble::run_ble_daemon(Path::new(&args[1])));
    }

    // 1b. Internal CC1101 + NFC Cap bridge (`panel --cap-bridge <dir> <engine_pid>`)
    if args.len() == 3 && args[0] == "--cap-bridge" {
        let pid = args[2].parse::<i32>().unwrap_or(0);
        std::process::exit(subghz::run_cap_bridge(Path::new(&args[1]), pid));
    }
    // 1c. Cap NFC self-test (`panel --cap-nfc-probe`): WUPA + CL1 on the real chip
    if args.len() == 1 && args[0] == "--cap-nfc-probe" {
        std::process::exit(nfc::probe());
    }

    // 2. Direct / legacy invocation (`panel /path/to/qemu-system-arm [--smoke-test]`)
    if !args.is_empty() && !args[0].starts_with('-') {
        let smoke = args.len() == 2 && args[1] == "--smoke-test";
        if args.len() > 2 || (args.len() == 2 && !smoke) {
            eprintln!("Usage: panel [QEMU_PATH [--smoke-test]]");
            std::process::exit(2);
        }
        std::process::exit(run_panel_supervisor(Path::new(&args[0]), &self_exe, smoke));
    }

    let mut root = launcher::data_root();

    // 3. GitHub update check (`cz-unleashed --check-update`)
    if args.len() == 1 && args[0] == "--check-update" {
        let profile = launcher::resolve_profile_dir(&root).unwrap_or_else(|_| root.join("profile"));
        if let Err(e) = launcher::cli_check_update(&profile) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    // 4. Download & install/upgrade/reinstall/reset/uninstall Unleashed Extra
    if !args.is_empty() && args[0] == "--update" {
        if args.len() > 2 {
            eprintln!("Usage: cz-unleashed --update [PATH_TO_UPDATE_TGZ]");
            std::process::exit(1);
        }
        let local = args.get(1).map(|s| Path::new(s.as_str()));
        if let Err(e) = launcher::cli_run_update(&root, local, false) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    if !args.is_empty() && (args[0] == "--reinstall" || args[0] == "--reset") {
        let mut clean = args[0] == "--reset";
        let mut local: Option<&Path> = None;
        for a in &args[1..] {
            if a == "--clean" {
                clean = true;
            } else if !a.starts_with('-') && local.is_none() {
                local = Some(Path::new(a.as_str()));
            } else {
                eprintln!("Usage: cz-unleashed --reinstall [--clean] [PATH_TO_UPDATE_TGZ]");
                std::process::exit(1);
            }
        }
        if let Err(e) = launcher::cli_run_update(&root, local, clean) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    if args.len() == 1 && (args[0] == "--uninstall-firmware" || args[0] == "--uninstall") {
        if let Err(e) = launcher::cli_uninstall_firmware(&root) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    // 5. HMP & Flipper CLI helpers
    if !args.is_empty() && args[0] == "--hmp" {
        if args.len() < 2 {
            eprintln!("Usage: cz-unleashed --hmp COMMAND");
            std::process::exit(1);
        }
        let profile = launcher::resolve_profile_dir(&root).unwrap_or_else(|_| root.join("profile"));
        match launcher::run_hmp(&profile, &args[1..].join(" ")) {
            Ok(out) => {
                if !out.is_empty() {
                    println!("{out}");
                }
                return;
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }

    if !args.is_empty() && args[0] == "--cli" {
        let profile = launcher::resolve_profile_dir(&root).unwrap_or_else(|_| root.join("profile"));
        if let Err(e) = launcher::run_cli(&profile, &args[1..]) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    // 6. Standard launch / --smoke-test [--package PATH]
    let mut smoke_test = false;
    let mut smoke_pkg: Option<PathBuf> = env::var("CZ_UNLEASHED_PACKAGE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--smoke-test" => {
                smoke_test = true;
                idx += 1;
            }
            "--package" if idx + 1 < args.len() => {
                smoke_pkg = Some(PathBuf::from(&args[idx + 1]));
                idx += 2;
            }
            _ => {
                eprintln!(
                    "Usage: cz-unleashed [--check-update | --update [TGZ] | --reinstall [--clean] [TGZ] | --reset [TGZ] | --uninstall-firmware | --smoke-test [--package TGZ] | --cli CMD... | --hmp CMD]"
                );
                std::process::exit(1);
            }
        }
    }

    if let Some(p) = smoke_pkg.as_mut() {
        if p.is_relative() {
            if let Ok(cwd) = env::current_dir() {
                *p = cwd.join(&p);
            }
        }
    }

    if smoke_test {
        root = root.join("self-test");
        println!(
            "Test logs and screenshots in {}",
            root.join("profile").display()
        );
    }

    let _session_lock = match launcher::lock_session(&root) {
        Ok(f) => {
            use std::os::unix::io::AsRawFd;
            launcher::clear_cloexec(f.as_raw_fd());
            f
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let device = match launcher::resolve_profile_dir(&root) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Cannot prepare Unleashed profile: {e}");
            std::process::exit(1);
        }
    };

    if let Some(pkg) = smoke_pkg {
        if let Err(e) = firmware::install_update_tgz(&pkg, &device, |_| {}) {
            eprintln!("Cannot install {}: {e}", pkg.display());
            std::process::exit(1);
        }
    }

    if let Err(e) = env::set_current_dir(&device) {
        eprintln!("Cannot start Unleashed: chdir {}: {e}", device.display());
        std::process::exit(1);
    }

    let _ = fs::remove_file("usb.want");
    for name in ["uart.log", "engine.log"] {
        if Path::new(name).exists() {
            let _ = fs::rename(name, format!("{name}.prev"));
        }
    }

    let qemu_path = here.join("qemu-system-arm");
    let _ = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open("engine.log");
    std::process::exit(run_panel_supervisor(&qemu_path, &self_exe, smoke_test));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{CZ_LCD_MODES, CZ_THEMES};
    use crate::ble::*;
    use crate::draw::lcd_colors;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::collections::BTreeSet;
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    #[test]
    fn protocol_and_dedup_and_cyberdeck_ui() {
        let mut p = PanelState::default();
        assert!(consume(&mut p, "hello flipperemu panel 1").0 && p.hello);
        assert!(!consume(&mut p, "lcd abc").0);
        assert!(!consume(&mut p, "backlight 256").0);
        assert!(consume(&mut p, "backlight 255").0 && p.light == 255);
        assert!(!consume(&mut p, "led ffffzz").0);
        assert!(consume(&mut p, "led 10A0f0").0 && p.led == 0x10a0f0);

        let mut hex = vec![b'0'; 2048];
        hex[0] = b'8';
        for b in &mut hex[36..56] {
            *b = b'f';
        }
        hex[2047] = b'1';
        let msg = format!("lcd {}", String::from_utf8(hex.clone()).unwrap());
        let (ok1, dirty1) = consume(&mut p, &msg);
        assert!(ok1 && dirty1 && p.frames == 1 && p.lit);
        let (ok2, dirty2) = consume(&mut p, &msg);
        assert!(ok2 && !dirty2 && p.frames == 2);

        for lm in 0..CZ_LCD_MODES {
            let (paper, ink) = lcd_colors(lm, 255);
            let p_lum = ((paper >> 16) & 0xff) * 3 + ((paper >> 8) & 0xff) * 6 + (paper & 0xff);
            let i_lum = ((ink >> 16) & 0xff) * 3 + ((ink >> 8) & 0xff) * 6 + (ink & 0xff);
            assert!(
                p_lum > i_lum * 4,
                "LCD mode {lm} must not be photo-negative"
            );
        }

        assert_eq!(os_theme_to_lcd_mode(0), 1); // Kali Dark -> LCD:Kali
        assert_eq!(os_theme_to_lcd_mode(1), 0); // OG Flipper -> LCD:OG
        assert_eq!(os_theme_to_lcd_mode(2), 2); // Flipper Mono -> LCD:Mono
        assert_eq!(os_theme_to_lcd_mode(3), 3); // Catppuccin Mocha -> LCD:Mocha
        assert_eq!(lcd_colors(3, 255), (0xcba6f7, 0x1e1e2e)); // Base on Mauve
        for slug in ["catppuccin-mocha\n", "catppuccin_mocha", "Mocha"] {
            assert_eq!(crate::hw::parse_theme_slug(slug), Some(3), "{slug:?}");
        }

        let mut fb = Framebuffer::default();
        for (th, theme) in CZ_THEMES.iter().enumerate() {
            for lm in 0..CZ_LCD_MODES {
                for cf in [
                    InfoConfirm::None,
                    InfoConfirm::ReinstallKeepData,
                    InfoConfirm::FactoryReset,
                    InfoConfirm::Uninstall,
                ] {
                    let active_slot = match (lm == 2, cf) {
                        (true, InfoConfirm::FactoryReset) => 2,
                        (true, InfoConfirm::Uninstall) => 3,
                        _ => 1,
                    };
                    let ui = CzUiState {
                        fw_badge: "097e",
                        fw_full: "unlshd-097e",
                        update_hint: "Up to date",
                        can_trigger_upgrade: false,
                        info_confirm: cf,
                        guest_fault: lm == 0 && cf == InfoConfirm::None,
                        setup_card: SetupCard::None,
                        paused: false,
                        muted: false,
                        ir_active: true,
                        show_info: lm == 2,
                        lcd_mode: lm,
                        os_theme: th,
                        pressed_slot: Some(active_slot),
                        battery: 87,
                        charging: true,
                        wifi_connected: true,
                        wifi_quality: 74,
                        ethernet: 2,
                        ble_state: "BLE ON",
                        cap_state: "",
                        nfc_state: "",
                        ir_tx_node: "/dev/lirc0",
                        ir_rx_node: "/dev/lirc1",
                    };
                    fb.draw_cyberdeck(&p, &ui);
                    assert_eq!(fb.get(160, 0) & 0x00ff_ffff, theme.bar_bg);
                    let px_x = 22 + active_slot * 56 + 20;
                    assert_eq!(fb.get(px_x, 168) & 0x00ff_ffff, theme.press_bg);
                    assert_eq!(fb.get(22, 168) & 0x00ff_ffff, theme.soft_edge);
                }
            }
        }
    }

    #[test]
    fn github_extra_parser_dfu_and_nondestructive_fat32_upgrade() {
        let sample_json = r#"{
            "tag_name": "unlshd-097",
            "assets": [
                {"name": "flipper-z-f7-update-unlshd-097.tgz", "size": 5141261, "browser_download_url": "https://example.invalid/std.tgz"},
                {"name": "flipper-z-f7-update-unlshd-097c.tgz", "size": 3066580, "browser_download_url": "https://example.invalid/c.tgz"},
                {"name": "flipper-z-f7-update-unlshd-097e.tgz", "size": 21950913, "digest": "sha256:a54c503812967ec93f7b9402eb20cb72341de5ec8536104c7828be2011dc1f98", "browser_download_url": "https://example.invalid/extra.tgz"}
            ]
        }"#;
        let asset = firmware::parse_github_extra_release(sample_json).unwrap();
        assert_eq!(asset.asset_name, "flipper-z-f7-update-unlshd-097e.tgz");
        assert_eq!(asset.version_label, "unlshd-097e");
        assert_eq!(asset.version_short, "097e");
        assert_eq!(
            asset.sha256.as_deref(),
            Some("a54c503812967ec93f7b9402eb20cb72341de5ec8536104c7828be2011dc1f98")
        );

        // Build a synthetic DfuSe + resources.tar update .tgz (v1 -> v2) and verify
        // both /int LittleFS flash bytes AND user SD files survive an upgrade!
        fn make_dfu(payload: &[u8]) -> Vec<u8> {
            let mut d = Vec::new();
            d.extend_from_slice(b"DfuSe\x01");
            d.extend_from_slice(&0u32.to_le_bytes());
            d.push(1); // 1 target
            let mut tgt = [0u8; 274];
            tgt[..6].copy_from_slice(b"Target");
            tgt[270..274].copy_from_slice(&1u32.to_le_bytes());
            d.extend_from_slice(&tgt);
            d.extend_from_slice(&firmware::FLASH_BASE.to_le_bytes());
            d.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            d.extend_from_slice(payload);
            d
        }

        fn make_test_tgz(path: &Path, ver: &str, fw_byte: u8, manifest_txt: &[u8]) {
            let mut res_tar_buf = Vec::new();
            {
                let mut tb = tar::Builder::new(&mut res_tar_buf);
                let mut h = tar::Header::new_gnu();
                h.set_size(manifest_txt.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                tb.append_data(&mut h, "Manifest", manifest_txt).unwrap();
                // Also append > 5 MiB of payload after Manifest to exceed the 4 MiB block cache
                // and verify early FAT + root-directory blocks survive eviction & reload!
                let big = vec![0x5Au8; 5 * 1024 * 1024 + 12345];
                let mut h_big = tar::Header::new_gnu();
                h_big.set_size(big.len() as u64);
                h_big.set_mode(0o644);
                h_big.set_cksum();
                tb.append_data(&mut h_big, "apps/big_payload.fap", big.as_slice())
                    .unwrap();
                let mut h_tail = tar::Header::new_gnu();
                h_tail.set_size(11);
                h_tail.set_mode(0o644);
                h_tail.set_cksum();
                tb.append_data(&mut h_tail, "u2f/tail.txt", &b"TAIL_MARKER"[..])
                    .unwrap();
                tb.finish().unwrap();
            }
            let f = fs::File::create(path).unwrap();
            let gz = GzEncoder::new(f, Compression::fast());
            let mut outer = tar::Builder::new(gz);
            let dir_prefix = format!("f7-update-{ver}");

            let fuf = format!("Filetype: Flipper firmware upgrade configuration\nVersion: 2\nTarget: 7\nInfo: {ver}\n");
            let mut h1 = tar::Header::new_gnu();
            h1.set_size(fuf.len() as u64);
            h1.set_mode(0o644);
            h1.set_cksum();
            outer
                .append_data(&mut h1, format!("{dir_prefix}/update.fuf"), fuf.as_bytes())
                .unwrap();

            let dfu = make_dfu(&vec![fw_byte; 8192]);
            let mut h2 = tar::Header::new_gnu();
            h2.set_size(dfu.len() as u64);
            h2.set_mode(0o644);
            h2.set_cksum();
            outer
                .append_data(
                    &mut h2,
                    format!("{dir_prefix}/firmware.dfu"),
                    dfu.as_slice(),
                )
                .unwrap();

            let mut h3 = tar::Header::new_gnu();
            h3.set_size(res_tar_buf.len() as u64);
            h3.set_mode(0o644);
            h3.set_cksum();
            outer
                .append_data(
                    &mut h3,
                    format!("{dir_prefix}/resources.tar"),
                    res_tar_buf.as_slice(),
                )
                .unwrap();
            outer.into_inner().unwrap().finish().unwrap();
        }

        let dir = env::temp_dir().join(format!("cz-fw-upg-{}", unsafe { libc::getpid() }));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let tgz1 = dir.join("v1.tgz");
        let tgz2 = dir.join("v2.tgz");
        let prof = dir.join("profile");
        make_test_tgz(&tgz1, "unlshd-096e", 0xAA, b"manifest-v1-long-content");
        make_test_tgz(&tgz2, "unlshd-097e", 0xBB, b"manifest-v2");

        // 1. Fresh install of unlshd-096e
        let v1 = firmware::install_update_tgz(&tgz1, &prof, |_| {}).unwrap();
        assert_eq!(v1, "unlshd-096e");
        assert!(firmware::profile_has_images(&prof));

        // Simulate /int/.bt.keys BLE bond data at flash offset 0xB8000 (above firmware, below SFSA)
        let mut fl_bytes = fs::read(prof.join("flash.img")).unwrap();
        fl_bytes[0xB8000..0xB8008].copy_from_slice(b"BTBOND01");
        fs::write(prof.join("flash.img"), &fl_bytes).unwrap();

        // Simulate a user-saved Sub-GHz capture on sd.img
        {
            let sd_f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(prof.join("sd.img"))
                .unwrap();
            let fs_fat = fatfs::FileSystem::new(sd_f, fatfs::FsOptions::new()).unwrap();
            {
                let sub_dir = fs_fat.root_dir().create_dir("subghz").unwrap();
                let mut uf = sub_dir.create_file("my_garage.sub").unwrap();
                uf.write_all(b"USER_SAVED_CAPTURE").unwrap();
            }
            fs_fat.unmount().unwrap();
        }

        // 2. Non-destructive upgrade to unlshd-097e!
        let v2 = firmware::install_update_tgz(&tgz2, &prof, |_| {}).unwrap();
        assert_eq!(v2, "unlshd-097e");
        assert_eq!(
            firmware::read_installed_version(&prof).as_deref(),
            Some("unlshd-097e")
        );

        // Verify firmware updated to 0xBB AND /int BLE bond at 0xB8000 survived intact!
        let fl_after = fs::read(prof.join("flash.img")).unwrap();
        assert_eq!(fl_after[0], 0xBB);
        assert_eq!(&fl_after[0xB8000..0xB8008], b"BTBOND01");

        // Verify Manifest truncated & updated to "manifest-v2" AND user's my_garage.sub survived!
        {
            let sd_f = fs::File::open(prof.join("sd.img")).unwrap();
            let fs_fat = fatfs::FileSystem::new(sd_f, fatfs::FsOptions::new()).unwrap();
            let mut mf = fs_fat.root_dir().open_file("Manifest").unwrap();
            let mut m_buf = Vec::new();
            mf.read_to_end(&mut m_buf).unwrap();
            assert_eq!(m_buf, b"manifest-v2");

            let mut uf = fs_fat.root_dir().open_file("subghz/my_garage.sub").unwrap();
            let mut u_buf = Vec::new();
            uf.read_to_end(&mut u_buf).unwrap();
            assert_eq!(u_buf, b"USER_SAVED_CAPTURE");
        }

        // 3. Clean Factory Reset (`clean_wipe = true`) wipes /int BLE bonds AND user SD files!
        fs::write(prof.join("lcd.theme"), b"kali\n").unwrap();
        let v3 = firmware::install_update_tgz_opts(&tgz2, &prof, true, |_| {}).unwrap();
        assert_eq!(v3, "unlshd-097e");
        let fl_clean = fs::read(prof.join("flash.img")).unwrap();
        assert_eq!(fl_clean[0], 0xBB);
        assert_eq!(&fl_clean[0xB8000..0xB8008], &[0xFF; 8]);
        {
            let sd_f = fs::File::open(prof.join("sd.img")).unwrap();
            let fs_fat = fatfs::FileSystem::new(sd_f, fatfs::FsOptions::new()).unwrap();
            let mut mf = fs_fat.root_dir().open_file("Manifest").unwrap();
            let mut m_buf = Vec::new();
            mf.read_to_end(&mut m_buf).unwrap();
            assert_eq!(m_buf, b"manifest-v2");
            assert!(fs_fat.root_dir().open_file("u2f/tail.txt").is_ok());
            assert!(fs_fat.root_dir().open_file("subghz/my_garage.sub").is_err());
        }

        // 4. Uninstall Firmware removes flash.img/sd.img/firmware.version while preserving lcd.theme!
        let freed = firmware::uninstall_firmware(&prof).unwrap();
        assert!(freed >= (firmware::FLASH_SIZE as u64) + firmware::SD_SIZE);
        assert!(!firmware::profile_has_images(&prof));
        assert!(firmware::read_installed_version(&prof).is_none());
        assert_eq!(
            fs::read_to_string(prof.join("lcd.theme")).unwrap(),
            "kali\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ir_usb_battery_and_ble_tests() {
        let ir_sample = "Filetype: IR signals file\nVersion: 1\n#\n\
                         name: tx_00001\ntype: raw\nfrequency: 38000\n\
                         duty_cycle: 0.330000\ndata: 9000 4500 560 560 560 1690\n";
        let (freq, duty, pulses) = ir::parse_flipper_ir_text(ir_sample).unwrap();
        assert_eq!((freq, duty, pulses.len()), (38_000, 33, 5));

        let fz_kbd = [0x01u8, 0x02, 0x00, 0x04, 0x05, 0, 0, 0, 0];
        let hidg = usb::hid_translate_keyboard_report(&fz_kbd).unwrap();
        assert_eq!(&hidg[..4], &[0x02, 0x00, 0x04, 0x05]);

        let ad = parse_ad_structures("0201060d09466c6970706572204b616c690303823005ffe1000680");
        assert_eq!(ad.name.as_deref(), Some("Flipper Kali"));
        assert!(ad
            .uuids
            .contains(&"00003082-0000-1000-8000-00805f9b34fb".to_string()));

        let mut devs = BTreeSet::new();
        devs.insert("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".to_string());
        let (mac, _) = resolve_peer_mac(None, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF", &devs, None);
        assert_eq!(mac, "AA:BB:CC:DD:EE:FF");

        let dir = env::temp_dir().join(format!("cz-ble-sock2-{}", unsafe { libc::getpid() }));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("ble.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let srv = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _ = conn.write_all(b"hello flipperemu ble 1\n");
            let mut rdr = BufReader::new(conn.try_clone().unwrap());
            let mut seen = Vec::new();
            let mut line = String::new();
            while rdr.read_line(&mut line).unwrap_or(0) > 0 {
                let tr = line.trim().to_string();
                seen.push(tr.clone());
                if tr.starts_with("connect ") {
                    let _ = conn.write_all(b"connected handle=0x0001\n");
                } else if tr.starts_with("mtu ") {
                    let n = tr.split_whitespace().nth(1).unwrap_or("185");
                    let _ = conn.write_all(format!("mtu {n}\n").as_bytes());
                    if n == "512" {
                        break;
                    }
                } else if tr.starts_with("pair ") && tr.contains("pin=482910") {
                    let _ = conn.write_all(b"pairing compare 482910\n");
                } else if tr == "confirm yes" {
                    let _ = conn.write_all(b"paired bonded=1\n");
                }
                line.clear();
            }
            seen
        });

        let (tx, _rx) = mpsc::channel();
        let stop = AtomicBool::new(false);
        let client = BleSockClient::connect(&sock_path, tx, &stop).unwrap();
        assert!(client.pair_with_numeric_pin("80:39:8C:12:30:A1", 482_910, Duration::from_secs(3)));
        client.sync_mtu(512);
        client.close();
        let seen = srv.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(seen
            .iter()
            .any(|l| l == "pair io=yesno bond=1 sc=1 mitm=1 pin=482910"));
        assert!(seen.iter().any(|l| l == "mtu 512"));
    }
}
