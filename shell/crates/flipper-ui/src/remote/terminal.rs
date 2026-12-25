//! One USB browser tab can attach to a handheld zmx session. The WebSocket owns
//! the client and its PTY. The session itself belongs to the user manager.
use super::{
    tls::Wire,
    vnc::{accept_key, close_payload, read_bounded_frame, write_frame},
    write_response,
};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, BufReader, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

const NAMES: [&str; 6] = ["term1", "term2", "term3", "term4", "term5", "term6"];
const DEFAULT_SHELL: &str = "/usr/bin/zsh";
static ACTIVE: Mutex<()> = Mutex::new(());
const MAX_INPUT: u64 = 4096;

fn valid_login_shell(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path).is_absolute()
        && std::fs::metadata(path)
            .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        && CString::new(path).is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 })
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

fn resolve_login_shell_from(pw_shell: Option<&str>, env_shell: Option<&str>) -> String {
    pw_shell
        .filter(|s| valid_login_shell(s))
        .or_else(|| env_shell.filter(|s| valid_login_shell(s)))
        .unwrap_or(DEFAULT_SHELL)
        .to_owned()
}

fn resolve_login_shell() -> String {
    let uid = unsafe { libc::geteuid() };
    let pw = passwd_shell_with_cap(uid, 1024);
    let env = std::env::var("SHELL").ok();
    resolve_login_shell_from(pw.as_deref(), env.as_deref())
}

fn select(request: &str, dir: &Path) -> Option<&'static str> {
    NAMES.into_iter().find(|name| {
        if request == "new" {
            !dir.join(name).try_exists().unwrap_or(true)
        } else {
            request == *name
        }
    })
}

fn resize(pty: &File, size: &[u8]) -> io::Result<()> {
    let Ok([a, b, c, d]) = <[u8; 4]>::try_from(size) else {
        return Err(io::Error::other("bad terminal size"));
    };
    let size = libc::winsize {
        ws_col: u16::from_be_bytes([a, b]).clamp(10, 300),
        ws_row: u16::from_be_bytes([c, d]).clamp(3, 120),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the fd and the winsize buffer live through ioctl.
    if unsafe { libc::ioctl(pty.as_raw_fd(), libc::TIOCSWINSZ, &size) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Client {
    pty: File,
    child: Child,
}

impl Drop for Client {
    fn drop(&mut self) {
        // Only the attach client, never the persistent shell or its group.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(mut cmd: Command) -> io::Result<Client> {
    // SAFETY: each successful open hands ownership to File immediately.
    // CLOEXEC on both sides prevents other panel launches keeping the PTY open.
    let (master, slave) = unsafe {
        let flags = libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOCTTY;
        let fd = libc::posix_openpt(flags | libc::O_NONBLOCK);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let master = File::from_raw_fd(fd);
        if libc::grantpt(fd) < 0 || libc::unlockpt(fd) < 0 {
            return Err(io::Error::last_os_error());
        }
        let slave = libc::ioctl(fd, libc::TIOCGPTPEER, flags);
        if slave < 0 {
            return Err(io::Error::last_os_error());
        }
        (master, File::from_raw_fd(slave))
    };
    resize(&master, &[0, 80, 0, 24])?;
    cmd.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave);
    // SAFETY: between fork and exec only perform system calls. The child
    // has fd 0 on the slave and must not inherit panel network capabilities.
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0) < 0
                || libc::setsid() < 0
                || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(Client { pty: master, child: cmd.spawn()? })
}

fn attach(name: &str, dir: &Path) -> io::Result<Client> {
    if unsafe { libc::geteuid() } == 0 {
        return Err(io::Error::other("a user session is required"));
    }
    let resolved_shell = resolve_login_shell();
    let zmx = "/usr/bin/zmx";
    let mut cmd =
        if !dir.join(name).exists() && crate::xdg::runtime_dir().join("systemd/private").exists() {
            let mut scope = Command::new("/usr/bin/systemd-run");
            scope.args(["--user", "--scope", "--quiet", "--collect", "--", zmx]);
            scope
        } else {
            Command::new(zmx)
        };
    cmd.args(["attach", name])
        .env("SHELL", &resolved_shell)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("ZMX_DIR", dir)
        .env_remove("ZMX_SESSION")
        .env_remove("SUDO_ASKPASS")
        .env_remove("LD_PRELOAD");
    spawn(cmd)
}

// Nonblocking master on both sides. A shell that has stopped reading cannot
// keep the browser worker alive indefinitely.
fn poll(pty: &File, event: libc::c_short, timeout: i32) -> io::Result<bool> {
    let mut fd = libc::pollfd { fd: pty.as_raw_fd(), events: event, revents: 0 };
    // SAFETY: poll receives one live descriptor and one writable pollfd.
    match unsafe { libc::poll(&mut fd, 1, timeout) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(false),
        _ => Ok(true),
    }
}

fn output(mut pty: &File, out: &Mutex<Wire>, done: &AtomicBool) -> io::Result<()> {
    let mut ping = Instant::now();
    let mut buf = [0; 4096];
    while !done.load(Ordering::Acquire) {
        if ping.elapsed() >= Duration::from_secs(15) {
            write_frame(&mut *out.lock().unwrap(), 9, &[])?;
            ping = Instant::now();
        }
        if poll(pty, libc::POLLIN, 200)? {
            let n = pty.read(&mut buf)?;
            if n == 0 {
                break;
            }
            write_frame(&mut *out.lock().unwrap(), 2, &buf[..n])?;
        }
    }
    Ok(())
}

fn input(mut pty: &File, mut reader: BufReader<Wire>, out: &Mutex<Wire>) -> io::Result<()> {
    while let Some((op, data)) = read_bounded_frame(&mut reader, MAX_INPUT, true)? {
        match op {
            2 => match data.split_first() {
                Some((0, keys)) => {
                    let mut left = keys;
                    while !left.is_empty() {
                        if !poll(pty, libc::POLLOUT, 1000)? {
                            return Err(io::Error::other("terminal busy"));
                        }
                        let n = pty.write(left)?;
                        if n == 0 {
                            return Ok(());
                        }
                        left = &left[n..];
                    }
                }
                Some((1, dims)) => resize(pty, dims)?,
                _ => break,
            },
            8 => break,
            9 => write_frame(&mut *out.lock().unwrap(), 10, &data)?,
            10 => (),
            _ => break,
        }
    }
    Ok(())
}

pub(super) fn bridge(
    mut ws: Wire,
    reader: BufReader<Wire>,
    key: &str,
    request: &str,
) -> io::Result<()> {
    if !NAMES.contains(&request) && request != "new" {
        return write_response(&mut ws, "400 Bad Request", "text/plain", b"Unknown session");
    }
    ws.set_read_timeout(Some(Duration::from_secs(45)))?;
    ws.set_write_timeout(Some(Duration::from_secs(3)))?;
    write!(
        ws,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                Sec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(key)
    )?;
    ws.flush()?;
    let Ok(_active) = ACTIVE.try_lock() else {
        return write_frame(
            &mut ws,
            8,
            &close_payload(1013, "Close the other browser terminal first."),
        );
    };
    let dir = crate::xdg::runtime_dir().join("zmx");
    let Some(name) = select(request, &dir) else {
        return write_frame(&mut ws, 8, &close_payload(1008, "All six sessions are in use."));
    };
    let Ok(client) = attach(name, &dir) else {
        return write_frame(&mut ws, 8, &close_payload(1011, "Could not attach to zmx."));
    };
    write_frame(&mut ws, 1, name.as_bytes())?;
    let out = Mutex::new(ws.clone());
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        std::thread::Builder::new().name("web-terminal".into()).spawn_scoped(scope, || {
            let _ = output(&client.pty, &out, &done);
            if !done.load(Ordering::Acquire) {
                let _ = ws.shutdown(Shutdown::Both);
            }
        })?;
        let result = input(&client.pty, reader, &out);
        done.store(true, Ordering::Release);
        result
    })?;
    drop(client);
    drop(_active);
    write_frame(&mut ws, 8, &close_payload(1000, "Detached"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_handheld_names_can_be_selected() {
        let dir = std::env::temp_dir().join(format!("cz-pty-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for invalid in ["term7", "term1&run=true", "../term1", "", "--help"] {
            assert_eq!(select(invalid, &dir), None);
        }
        for name in NAMES {
            assert_eq!(select("new", &dir), Some(name));
            File::create(dir.join(name)).unwrap();
            assert_eq!(select(name, &dir), Some(name));
        }
        assert_eq!(select("new", &dir), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_oversized_unmasked_and_fragmented_terminal_frames() {
        for bytes in [[0x82, 0xfe, 0x10, 1], [0x82, 0, 0, 0], [2, 0x80, 0, 0]] {
            assert!(read_bounded_frame(&mut bytes.as_slice(), MAX_INPUT, true).is_err());
        }
    }

    #[test]
    fn terminal_has_controlling_tty_and_reaps_child() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "read line; stty size </dev/tty; read line"]);
        let mut client = spawn(cmd).unwrap();
        resize(&client.pty, &[0, 100, 0, 30]).unwrap();
        client.pty.write_all(b"test\n").unwrap();
        let mut bytes = Vec::new();
        for _ in 0..5 {
            if !poll(&client.pty, libc::POLLIN, 1000).unwrap() {
                break;
            }
            let mut buf = [0; 128];
            let n = client.pty.read(&mut buf).unwrap();
            bytes.extend_from_slice(&buf[..n]);
            if bytes.ends_with(b"30 100\r\n") {
                break;
            }
        }
        assert!(bytes.ends_with(b"30 100\r\n"));
        let pid = client.child.id();
        drop(client);
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
    }

    #[test]
    fn resolves_live_login_shell_with_env_and_default_fallbacks() {
        let dir = std::env::temp_dir().join(format!("cz-sh-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let exec_pw = dir.join("custom-shell");
        std::fs::write(&exec_pw, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exec_pw, std::fs::Permissions::from_mode(0o755)).unwrap();
        let exec_pw_s = exec_pw.to_str().unwrap();

        let non_exec = dir.join("non-exec-shell");
        std::fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        let non_exec_s = non_exec.to_str().unwrap();

        assert_eq!(resolve_login_shell_from(Some(exec_pw_s), Some("/bin/sh")), exec_pw_s);
        assert_eq!(resolve_login_shell_from(Some("/no/such/shell"), Some("/bin/sh")), "/bin/sh");
        assert_eq!(resolve_login_shell_from(Some(non_exec_s), Some("/bin/sh")), "/bin/sh");
        assert_eq!(resolve_login_shell_from(Some("relative/sh"), Some("/bin/sh")), "/bin/sh");
        assert_eq!(
            resolve_login_shell_from(Some(dir.to_str().unwrap()), Some("/bin/sh")),
            "/bin/sh"
        );
        assert_eq!(resolve_login_shell_from(None, Some("/no/such/shell")), DEFAULT_SHELL);
        assert_eq!(resolve_login_shell_from(Some(""), Some("")), DEFAULT_SHELL);

        let uid = unsafe { libc::geteuid() };
        let grown = passwd_shell_with_cap(uid, 1);
        let direct = passwd_shell_with_cap(uid, 1024);
        assert_eq!(grown, direct);

        std::fs::remove_dir_all(dir).unwrap();
    }
}
