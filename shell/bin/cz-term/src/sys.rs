//! The Linux side: the framebuffer, backlight and battery files, PTYs, and the
//! child processes. All `unsafe` code of the terminal is in this file.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::prefs::{LCD_H, LCD_W};
use crate::render::rgb_of;
use crate::tx::{TxQueue, READ_MAX};

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

#[repr(C)]
#[derive(Default)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

/// The LCD framebuffer, mapped into memory and held with a shared `flock` so that
/// `czctl` knows an app owns the screen.
pub struct Framebuffer {
    _file: File,
    map: *mut u8,
    map_len: usize,
    line_length: usize,
    bpp: usize,
    xoffset: usize,
    yoffset: usize,
    xres: usize,
    yres: usize,
}

impl Framebuffer {
    pub fn open() -> Option<Framebuffer> {
        let env = std::env::var("LV_LINUX_FBDEV_DEVICE").ok().filter(|s| !s.is_empty());
        let devs = env.into_iter().chain(["/dev/fb_lcd", "/dev/fb0", "/dev/fb1"].map(String::from));
        for dev in devs {
            let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&dev) else {
                continue;
            };
            let fd = file.as_raw_fd();
            let mut fix = FbFixScreeninfo::default();
            let mut var = FbVarScreeninfo::default();
            // SAFETY: the ioctls fill structs laid out as in <linux/fb.h>; the mapping
            // is the size the driver reports and is unmapped in Drop.
            unsafe {
                if libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut fix) != 0
                    || libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut var) != 0
                    || fix.smem_len == 0
                {
                    continue;
                }
                let len = fix.smem_len as usize;
                let m = libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                );
                if m == libc::MAP_FAILED {
                    continue;
                }
                libc::flock(fd, libc::LOCK_SH);
                return Some(Framebuffer {
                    _file: file,
                    map: m as *mut u8,
                    map_len: len,
                    line_length: fix.line_length as usize,
                    bpp: (var.bits_per_pixel / 8) as usize,
                    xoffset: var.xoffset as usize,
                    yoffset: var.yoffset as usize,
                    xres: var.xres as usize,
                    yres: var.yres as usize,
                });
            }
        }
        None
    }

    /// Copies a 320x170 RGB565 frame to the screen (16 bpp as is, 32 bpp as XRGB).
    pub fn blit(&mut self, frame: &[u16]) {
        let w = self.xres.min(LCD_W);
        let h = self.yres.min(LCD_H);
        // SAFETY: the map is valid for map_len bytes; every row write is checked to
        // end inside it.
        let map = unsafe { std::slice::from_raw_parts_mut(self.map, self.map_len) };
        for y in 0..h {
            let start = (y + self.yoffset) * self.line_length + self.xoffset * self.bpp;
            let src = &frame[y * LCD_W..y * LCD_W + w];
            match self.bpp {
                2 => {
                    let Some(dst) = map.get_mut(start..start + w * 2) else { return };
                    for (d, &p) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src) {
                        *d = p.to_ne_bytes();
                    }
                }
                4 => {
                    let Some(dst) = map.get_mut(start..start + w * 4) else { return };
                    for (d, &p) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
                        let (r, g, b) = rgb_of(p);
                        let v = 0xFF00_0000u32 | (r as u32) << 16 | (g as u32) << 8 | b as u32;
                        *d = v.to_ne_bytes();
                    }
                }
                _ => return,
            }
        }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        // SAFETY: map and map_len come from the successful mmap in open().
        unsafe {
            libc::munmap(self.map as *mut libc::c_void, self.map_len);
        }
    }
}

fn read_long(p: &Path) -> Option<i64> {
    std::fs::read_to_string(p).ok()?.split_whitespace().next()?.parse().ok()
}

fn first_backlight() -> Option<std::path::PathBuf> {
    std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .flatten()
        .find(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
}

/// Turns the backlight back on when it is off. Returns true when it did, so the key
/// that woke the screen is not typed.
pub fn wake_backlight_if_off() -> bool {
    let Some(dir) = first_backlight() else { return false };
    let mx = read_long(&dir.join("max_brightness")).unwrap_or(-1);
    let cur = read_long(&dir.join("brightness")).unwrap_or(-1);
    let pwr = read_long(&dir.join("bl_power")).unwrap_or(0);
    if mx <= 0 || !(cur == 0 || pwr != 0) {
        return false;
    }
    let mut restore = (mx * 60 + 50) / 100;
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        if !rt.is_empty() {
            if let Some(sv) = read_long(&Path::new(&rt).join("czctl/saved-backlight")) {
                if sv > 0 && sv <= mx {
                    restore = sv;
                }
            }
        }
    }
    if cur > 0 {
        restore = cur;
    }
    let restore = restore.max(1);
    if pwr != 0 {
        let _ = std::fs::write(dir.join("bl_power"), "0\n");
    }
    let _ = std::fs::write(dir.join("brightness"), format!("{restore}\n"));
    true
}

/// Battery percent and whether any supply is charging.
pub fn battery() -> (Option<u8>, bool) {
    let mut pct = None;
    let mut charging = false;
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else { return (None, false) };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if let Some(v) = read_long(&e.path().join("capacity")).filter(|v| (0..=100).contains(v)) {
            pct = Some(v as u8);
        }
        if std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.starts_with("Charging"))
        {
            charging = true;
        }
    }
    (pct, charging)
}

pub fn clock() -> String {
    // SAFETY: localtime_r writes only into the given struct. tzset picks up a changed
    // time zone.
    let tm = unsafe {
        tzset();
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    let format = crate::prefs::czctl_file("clock_format")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    clock_text(tm.tm_hour, tm.tm_min, format.trim() == "12h")
}

fn clock_text(hour: i32, minute: i32, twelve: bool) -> String {
    if twelve {
        let half = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
    } else {
        format!("{hour:02}:{minute:02}")
    }
}

extern "C" {
    fn tzset();
}

pub fn monotonic() -> f64 {
    // SAFETY: clock_gettime writes only into the given struct.
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
    }
}

/// A child on a PTY: the master end, the child's pid (also its process group), and what
/// the child has not taken yet.
pub struct Pty {
    pub master: OwnedFd,
    pub pid: libc::pid_t,
    tx: TxQueue,
}

/// What a PTY child runs, prepared before the fork so the child does not allocate.
pub struct Spawn {
    /// Programs to try in order: the path for `execvp` and the argv. The first that
    /// starts runs; if none does, the child exits with 127.
    pub programs: Vec<(CString, Vec<CString>)>,
    pub env: Vec<(CString, CString)>,
    pub unset: Vec<CString>,
    pub chdir: Option<CString>,
    pub stdin_fd: Option<RawFd>,
}

/// The grid size, in cells and in pixels (`cell` is the cell's width and height), so
/// programs can size images to it.
pub fn winsize(cols: usize, rows: usize, cell: (usize, usize)) -> libc::winsize {
    libc::winsize {
        ws_row: rows as u16,
        ws_col: cols as u16,
        ws_xpixel: (cols * cell.0) as u16,
        ws_ypixel: (rows * cell.1) as u16,
    }
}

impl Pty {
    pub fn new(master: OwnedFd, pid: libc::pid_t) -> Pty {
        set_nonblocking(master.as_raw_fd());
        Pty { master, pid, tx: TxQueue::default() }
    }

    pub fn spawn(cols: usize, rows: usize, cell: (usize, usize), s: &Spawn) -> Option<Pty> {
        let ws = winsize(cols, rows, cell);
        let mut master: libc::c_int = -1;
        let programs: Vec<(&CString, Vec<*const libc::c_char>)> = s
            .programs
            .iter()
            .filter(|(_, argv)| !argv.is_empty())
            .map(|(path, argv)| {
                (
                    path,
                    argv.iter()
                        .map(|c| c.as_ptr())
                        .chain(std::iter::once(std::ptr::null()))
                        .collect(),
                )
            })
            .collect();
        // SAFETY: forkpty creates the PTY and the child. The child only calls
        // async-signal-safe functions on data prepared before the fork, then execs or
        // exits.
        let pid =
            unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), &ws) };
        if pid < 0 {
            return None;
        }
        if pid == 0 {
            unsafe {
                for (k, v) in &s.env {
                    libc::setenv(k.as_ptr(), v.as_ptr(), 1);
                }
                for k in &s.unset {
                    libc::unsetenv(k.as_ptr());
                }
                if let Some(dir) = &s.chdir {
                    if libc::chdir(dir.as_ptr()) == 0 {
                        libc::setenv(c"PWD".as_ptr(), dir.as_ptr(), 1);
                    }
                }
                if let Some(fd) = s.stdin_fd {
                    if libc::dup2(fd, 0) < 0 {
                        libc::_exit(127);
                    }
                    if fd > 2 {
                        libc::close(fd);
                    }
                }
                // Rust ignores SIGPIPE, and an ignored signal stays ignored across
                // exec: give the shell the default, so `yes | head` ends quietly.
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                for (path, argv) in &programs {
                    libc::execvp(path.as_ptr(), argv.as_ptr());
                }
                libc::_exit(127);
            }
        }
        // SAFETY: forkpty returned a new descriptor that nothing else owns.
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        Some(Pty::new(master, pid))
    }

    pub fn resize(&self, cols: usize, rows: usize, cell: (usize, usize)) {
        let ws = winsize(cols, rows, cell);
        // SAFETY: TIOCSWINSZ reads the winsize struct; kill only sends a signal.
        unsafe {
            libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws);
            if self.pid > 0 {
                libc::kill(-self.pid, libc::SIGWINCH);
            }
        }
    }

    fn file(&self) -> ManuallyDrop<File> {
        // SAFETY: the descriptor stays open, and ManuallyDrop keeps the File from closing it.
        ManuallyDrop::new(unsafe { File::from_raw_fd(self.master.as_raw_fd()) })
    }

    /// What is readable now, up to `READ_MAX`. `None` once the PTY is closed and empty.
    /// Then nobody is left to take the queue, and a write would not say so: Linux accepts it.
    pub fn read_all(&mut self, out: &mut Vec<u8>) -> Option<usize> {
        let mut f = self.file();
        let mut buf = [0u8; 4096];
        let mut got = 0;
        while got < READ_MAX {
            match f.read(&mut buf) {
                Ok(n) if n > 0 => {
                    out.extend_from_slice(&buf[..n]);
                    got += n;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Some(got),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                _ if got > 0 => break,
                _ => {
                    self.tx.clear();
                    return None;
                }
            }
        }
        Some(got)
    }

    /// Sends what the user types or pastes.
    pub fn write(&mut self, data: &[u8]) {
        self.tx.push(data);
        self.flush();
    }

    /// Sends the terminal's own answers and empties `replies`.
    pub fn reply(&mut self, replies: &mut Vec<u8>) {
        self.flush();
        self.tx.push_replies(replies);
        replies.clear();
        self.flush();
    }

    /// Writes as much of the queue as the PTY takes; for when `poll_fd` has an event.
    pub fn flush(&mut self) {
        let mut f = self.file();
        self.tx.flush(&mut *f);
    }

    pub fn poll_fd(&self) -> libc::pollfd {
        libc::pollfd { fd: self.master.as_raw_fd(), events: self.tx.events(), revents: 0 }
    }

    /// How many bytes the child has not taken yet.
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.tx.len()
    }

    /// The name of the PTY's foreground process group leader, such as `cha`.
    pub fn foreground(&self) -> Option<String> {
        // SAFETY: tcgetpgrp only reads the terminal's foreground group.
        let pg = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if pg <= 0 {
            return None;
        }
        let comm = std::fs::read_to_string(format!("/proc/{pg}/comm")).ok()?;
        Some(comm.trim_end().to_string())
    }

    pub fn signal(&self, sig: libc::c_int, group: bool) {
        // SAFETY: kill only sends a signal.
        unsafe {
            if group {
                libc::kill(-self.pid, sig);
            }
            libc::kill(self.pid, sig);
        }
    }
}

/// The program in front on the terminal that `pid` runs on: its pid and name. It finds
/// a program inside `zmx` too, whose PTY is not this terminal's.
pub fn foreground_of(pid: libc::pid_t) -> Option<(libc::pid_t, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let pg = tpgid(&stat).filter(|&pg| pg > 0)?;
    let comm = std::fs::read_to_string(format!("/proc/{pg}/comm")).ok()?;
    Some((pg, comm.trim_end().to_string()))
}

/// The foreground process group in a `/proc/<pid>/stat` line: field 8. The name before
/// it is in parentheses and may hold spaces.
fn tpgid(stat: &str) -> Option<libc::pid_t> {
    stat[stat.rfind(')')? + 1..].split_whitespace().nth(5)?.parse().ok()
}

/// Whether `pid` still runs: a zombie does not.
pub fn alive(pid: libc::pid_t) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        let state = s.rfind(')').and_then(|i| s[i + 1..].split_whitespace().next());
        !matches!(state, None | Some("Z" | "X"))
    })
}

pub fn set_nonblocking(fd: RawFd) {
    // SAFETY: fcntl on a descriptor this process owns.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL, 0);
        if fl >= 0 {
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
}

/// A file with `data`, read from the start, that disappears when closed: a memfd, or
/// an unlinked file in XDG_RUNTIME_DIR.
pub fn anon_buffer(data: &[u8]) -> Option<OwnedFd> {
    // SAFETY: memfd_create and mkstemp return new descriptors owned here.
    let fd = unsafe {
        let fd = libc::memfd_create(c"cz-ov-buf".as_ptr(), libc::MFD_CLOEXEC);
        if fd >= 0 {
            OwnedFd::from_raw_fd(fd)
        } else {
            let rt = std::env::var("XDG_RUNTIME_DIR").ok().filter(|s| !s.is_empty())?;
            let tmpl = CString::new(format!("{rt}/cz-ov-XXXXXX")).ok()?;
            let raw = tmpl.into_raw();
            let fd = libc::mkstemp(raw);
            let tmpl = CString::from_raw(raw);
            if fd < 0 {
                return None;
            }
            libc::unlink(tmpl.as_ptr());
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            OwnedFd::from_raw_fd(fd)
        }
    };
    let mut f = File::from(fd);
    f.write_all(data).ok()?;
    // SAFETY: lseek on the descriptor just written.
    unsafe {
        libc::lseek(f.as_raw_fd(), 0, libc::SEEK_SET);
    }
    Some(OwnedFd::from(f))
}

/// Reaps finished children; returns their pids.
pub fn reap() -> Vec<libc::pid_t> {
    let mut out = Vec::new();
    loop {
        let mut status = 0;
        // SAFETY: waitpid writes the status only.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
        out.push(pid);
    }
    out
}

pub fn executable(p: &str) -> bool {
    CString::new(p).is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 })
}

pub const DEFAULT_SHELL: &str = "/usr/bin/zsh";

pub fn valid_login_shell(p: &str) -> bool {
    !p.is_empty()
        && Path::new(p).is_absolute()
        && std::fs::metadata(p).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        && executable(p)
}

fn passwd_shell_with_cap(uid: libc::uid_t, mut cap: usize) -> Option<String> {
    cap = cap.max(1);
    loop {
        // SAFETY: zeroed libc::passwd is valid initial storage for getpwuid_r.
        let mut pwd = unsafe { std::mem::zeroed::<libc::passwd>() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0 as libc::c_char; cap];
        // SAFETY: pwd, buf, and result live across getpwuid_r; pw_shell points into buf.
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == libc::ERANGE {
            cap = cap.checked_mul(2).filter(|&n| n <= (1 << 20))?;
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_shell.is_null() {
            return None;
        }
        // SAFETY: getpwuid_r succeeded and NUL-terminated pw_shell inside buf.
        let sh = unsafe { CStr::from_ptr(pwd.pw_shell) }.to_str().ok()?;
        return (!sh.is_empty()).then(|| sh.to_owned());
    }
}

pub fn login_shell_from(pw_shell: Option<&str>, env_shell: Option<&str>) -> String {
    pw_shell
        .filter(|s| valid_login_shell(s))
        .or_else(|| env_shell.filter(|s| valid_login_shell(s)))
        .unwrap_or(DEFAULT_SHELL)
        .to_owned()
}

pub fn login_shell() -> String {
    let uid = unsafe { libc::geteuid() };
    let pw = passwd_shell_with_cap(uid, 1024);
    let env = std::env::var("SHELL").ok();
    login_shell_from(pw.as_deref(), env.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_has_two_formats() {
        for (hour, minute, long, short) in [
            (0, 5, "00:05", "12:05 AM"),
            (12, 0, "12:00", "12:00 PM"),
            (23, 59, "23:59", "11:59 PM"),
        ] {
            assert_eq!(clock_text(hour, minute, false), long);
            assert_eq!(clock_text(hour, minute, true), short);
        }
    }

    #[test]
    fn reads_the_foreground_group_and_state() {
        assert_eq!(tpgid("12 (a b) c) S 1 12 12 34816 77 4194560"), Some(77));
        assert_eq!(tpgid("garbage"), None);
        assert!(alive(std::process::id() as libc::pid_t));
        assert!(!alive(0));
    }

    #[test]
    fn the_foreground_program_is_named() {
        let c = |s: &str| CString::new(s).unwrap();
        let spawn = Spawn {
            programs: vec![(c("sleep"), vec![c("sleep"), c("5")])],
            env: Vec::new(),
            unset: Vec::new(),
            chdir: None,
            stdin_fd: None,
        };
        let pty = Pty::spawn(80, 24, (6, 12), &spawn).expect("forkpty");
        // The child is the test binary until its exec lands.
        let mut name = None;
        for _ in 0..200 {
            name = pty.foreground();
            if name.as_deref() == Some("sleep") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(foreground_of(pty.pid), Some((pty.pid, "sleep".to_string())));
        pty.signal(libc::SIGKILL, false);
        // SAFETY: waitpid on the child this test started.
        unsafe { libc::waitpid(pty.pid, std::ptr::null_mut(), 0) };
        assert_eq!(name.as_deref(), Some("sleep"));
    }

    #[test]
    fn a_full_pty_keeps_the_rest_until_it_closes() {
        let c = |s: &str| CString::new(s).unwrap();
        let spawn = Spawn {
            programs: vec![(c("sleep"), vec![c("sleep"), c("5")])],
            env: Vec::new(),
            unset: Vec::new(),
            chdir: None,
            stdin_fd: None,
        };
        let mut pty = Pty::spawn(80, 24, (6, 12), &spawn).expect("forkpty");
        assert_eq!(pty.poll_fd().events, libc::POLLIN);
        pty.write(&[b'\n'; 300_000]);
        assert!((1..300_000).contains(&pty.queued()), "{} bytes wait", pty.queued());
        assert_eq!(pty.poll_fd().events, libc::POLLIN | libc::POLLOUT);
        pty.signal(libc::SIGKILL, false);
        // SAFETY: waitpid on the child this test started.
        unsafe { libc::waitpid(pty.pid, std::ptr::null_mut(), 0) };
        let mut echo = Vec::new();
        while pty.read_all(&mut echo).is_some() {}
        assert_eq!((pty.queued(), pty.poll_fd().events), (0, libc::POLLIN));
    }

    #[test]
    fn login_shell_prefers_live_passwd_then_env_then_zsh() {
        let dir = std::env::temp_dir().join(format!("cz-term-sh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let custom = dir.join("my-shell");
        std::fs::write(&custom, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&custom, std::fs::Permissions::from_mode(0o755)).unwrap();
        let custom_s = custom.to_str().unwrap();

        let non_exec = dir.join("plain-file");
        std::fs::write(&non_exec, b"not executable\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        let non_exec_s = non_exec.to_str().unwrap();

        assert_eq!(login_shell_from(Some(custom_s), Some("/bin/sh")), custom_s);
        assert_eq!(login_shell_from(Some("/no/such/bin"), Some("/bin/sh")), "/bin/sh");
        assert_eq!(login_shell_from(Some(non_exec_s), Some("/bin/sh")), "/bin/sh");
        assert_eq!(login_shell_from(Some("rel/sh"), Some("/bin/sh")), "/bin/sh");
        assert_eq!(login_shell_from(Some(dir.to_str().unwrap()), Some("/bin/sh")), "/bin/sh");
        assert_eq!(login_shell_from(None, Some("/no/such/bin")), DEFAULT_SHELL);
        assert_eq!(login_shell_from(Some(""), None), DEFAULT_SHELL);

        let uid = unsafe { libc::geteuid() };
        assert_eq!(passwd_shell_with_cap(uid, 1), passwd_shell_with_cap(uid, 1024));

        std::fs::remove_dir_all(dir).unwrap();
    }
}
