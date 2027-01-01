//! Foreground panel actions only. sudo invokes this executable as askpass when
//! PAM wants a password. Background work continues to use sudo -n.
//! Helper input goes through a pipe separate from sudo askpass.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use zeroize::Zeroize;
/// For secrets handed to [`run_fed`].
pub use zeroize::Zeroizing;

pub fn clear(text: &mut String) {
    text.zeroize();
}

pub const CANCELLED: &str = "Cancelled";
pub const MAX_PASSWORD: usize = 255;
const PREFIX: &str = "cz-askpass-";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Lending hardware to an app: `what` names what is lent, and `asker` is the
    /// process that asked. The shell asks only when that is the app in front, or one
    /// of its own processes: the question is then that app's own.
    Hardware {
        what: &'static str,
        asker: u32,
    },
    Reboot,
    StockOs,
    Shutdown,
    Install,
    Remove,
    Update,
    Rollback,
    Radio,
    Sim,
    /// Settings > Security > Login Password.
    Password,
    /// Settings > Security > SSH.
    Ssh,
    /// Settings > Security > sudo.
    Sudo,
    /// Settings > Security > Harden.
    Harden,
    Vault,
}

impl Action {
    pub fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Hardware { what, .. } => (what, "Allow"),
            Self::Reboot => ("Reboot device", "Reboot"),
            Self::StockOs => ("Reboot to M5 Stock OS", "Reboot"),
            Self::Shutdown => ("Shut down device", "Shut down"),
            Self::Install => ("Install packages", "Install"),
            Self::Remove => ("Remove package", "Remove"),
            Self::Update => ("Update system", "Update"),
            Self::Rollback => ("Restore previous version", "Restore"),
            Self::Radio => ("Switch modem radio", "Apply"),
            Self::Sim => ("Switch SIM card", "Switch"),
            Self::Password => ("Change login password", "Change"),
            Self::Ssh => ("Change SSH login", "Apply"),
            Self::Sudo => ("Change how sudo asks", "Apply"),
            Self::Harden => ("Harden the device", "Apply"),
            Self::Vault => ("Encrypted storage", "Apply"),
        }
    }
}

struct Job {
    pid: u32,
    action: Action,
    prompted: bool,
    refusal: Option<&'static str>,
    output: bool,
    /// The password sudo is to get, already checked on the device: the panel does
    /// not ask for it a second time. Given once; a second ask is refused.
    answer: Option<Zeroizing<String>>,
}

/// What a job is given besides its arguments.
#[derive(Default)]
pub struct Feed {
    /// The login password, for sudo to take without asking on the panel.
    pub answer: Option<Zeroizing<String>>,
    /// The child's stdin. Nothing else reads it: sudo asks through askpass.
    pub stdin: Option<Zeroizing<Vec<u8>>>,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static PANEL: OnceLock<UnixListener> = OnceLock::new();

fn address(pid: u32) -> io::Result<SocketAddr> {
    SocketAddr::from_abstract_name(format!("{PREFIX}{pid}"))
}

/// Only the physical panel opens a listener. Abstract addresses leave no files.
pub fn listen() -> io::Result<()> {
    let socket = UnixListener::bind_addr(&address(std::process::id())?)?;
    socket.set_nonblocking(true)?;
    PANEL.set(socket).map_err(|_| io::Error::other("panel already listening"))
}

fn peer(socket: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SAFETY: cred and len point to writable buffers of the advertised sizes.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if cred.uid != unsafe { libc::getuid() } || cred.pid <= 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(cred.pid as u32)
}

/// Invoked as SUDO_ASKPASS. stdout is sudo's private pipe, closed before exec.
pub fn askpass(arg: &str) -> Option<io::Result<()>> {
    let panel = arg.strip_prefix(PREFIX)?.parse::<u32>().ok()?;
    Some((|| {
        let socket = UnixStream::connect_addr(&address(panel)?)?;
        if peer(&socket)? != panel {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        socket.set_read_timeout(Some(Duration::from_secs(125)))?;
        let mut secret = Zeroizing::new(Vec::with_capacity(MAX_PASSWORD + 1));
        socket.take(MAX_PASSWORD as u64 + 1).read_to_end(&mut secret)?;
        if secret.is_empty() || secret.len() > MAX_PASSWORD || secret.contains(&b'\n') {
            return Err(io::ErrorKind::Interrupted.into());
        }
        secret.push(b'\n');
        io::stdout().lock().write_all(&secret)
    })())
}

pub struct Request {
    socket: UnixStream,
    pid: u32,
    pub action: Action,
    pub retry: bool,
}

impl Request {
    pub fn pending(&self) -> bool {
        let mut fd = libc::pollfd { fd: self.socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: exactly one pollfd, with an open descriptor.
        unsafe { libc::poll(&mut fd, 1, 0) == 0 }
    }

    pub fn checking(&self) -> bool {
        JOBS.lock().unwrap().iter().any(|j| j.pid == self.pid && !j.output && j.refusal.is_none())
    }

    pub fn submit(&mut self, text: &mut String) {
        let result = self.socket.write_all(text.as_bytes());
        text.zeroize();
        let _ = self.socket.shutdown(std::net::Shutdown::Write);
        if result.is_err() {
            self.cancel();
        }
    }

    pub fn same_job(&self, other: &Self) -> bool {
        self.pid == other.pid
    }

    pub fn cancel(&self) {
        self.refuse(CANCELLED);
    }

    pub fn unavailable(&self) {
        self.refuse("Keyboard unavailable. Try again.");
    }

    fn refuse(&self, why: &'static str) {
        if let Some(job) = JOBS.lock().unwrap().iter_mut().find(|j| j.pid == self.pid) {
            job.refusal = Some(why);
        }
        // Closing without writing makes askpass fail, including on any later retry.
    }
}

/// The prompt argument is public. Only a direct child of our live sudo process
/// can receive a reply. Neither IPC clients nor app-provided strings name the action.
pub fn poll() -> Option<Request> {
    let (socket, _) = PANEL.get()?.accept().ok()?;
    let pid = peer(&socket).ok()?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let parent: u32 = status.lines().find_map(|s| s.strip_prefix("PPid:"))?.trim().parse().ok()?;
    let mut jobs = JOBS.lock().unwrap();
    let job = jobs.iter_mut().find(|j| j.pid == parent && j.refusal.is_none())?;
    job.output = false;
    let retry = std::mem::replace(&mut job.prompted, true);
    let mut request = Request { socket, pid: parent, action: job.action, retry };
    if retry && job.answer.is_some() {
        // The password given for it was not taken: nothing else is tried.
        job.refusal = Some("Password not accepted.");
        return None;
    }
    if let Some(mut answer) = job.answer.as_mut().map(|a| std::mem::take(&mut **a)) {
        drop(jobs);
        request.submit(&mut answer);
        return None;
    }
    Some(request)
}

struct Running(u32);

impl Running {
    pub fn spawn(
        action: Action,
        cmd: &mut Command,
        answer: Option<Zeroizing<String>>,
    ) -> io::Result<(Child, Self)> {
        let mut jobs = JOBS.lock().unwrap();
        let child = cmd.spawn()?;
        let pid = child.id();
        jobs.push(Job { pid, action, prompted: false, refusal: None, output: false, answer });
        Ok((child, Self(pid)))
    }

    pub fn output(&self) {
        if let Some(job) = JOBS.lock().unwrap().iter_mut().find(|j| j.pid == self.0) {
            job.output = true;
        }
    }

    pub fn finish(self, result: Result<(), String>) -> Result<(), String> {
        let jobs = JOBS.lock().unwrap();
        let job = jobs.iter().find(|job| job.pid == self.0).unwrap();
        if let Some(reason) = job.refusal {
            return Err(reason.into());
        }
        result.map_err(|why| {
            if why.contains("incorrect password") {
                "Password not accepted.".into()
            } else if why.contains("not allowed") || why.contains("not in the sudoers") {
                "Access denied for this account.".into()
            } else if why.contains("a password is required") {
                "Enter your password on the device.".into()
            } else {
                why
            }
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        JOBS.lock().unwrap().retain(|job| job.pid != self.0);
    }
}

pub fn run(action: Action, args: &[&str], log: impl FnMut(String)) -> Result<(), String> {
    run_fed(action, args, Feed::default(), log)
}

/// [`run`] for a request from the Web KVM. Only a `secure` page can show sudo's
/// question; for another one the command runs if sudo asks nothing, or else fails with
/// `refusal`, which says where to do it.
pub fn run_from_page(
    action: Action,
    args: &[&str],
    secure: bool,
    refusal: &str,
) -> Result<(), String> {
    if secure {
        return run(action, args, |_| {});
    }
    let out = Command::new("/usr/bin/sudo")
        .args(["-n", "--"])
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    Err(if error.contains("password is required") {
        refusal.to_string()
    } else {
        error.lines().last().unwrap_or("The package command failed.").to_string()
    })
}

/// [`run`], with a password for sudo and data for the child's stdin.
pub fn run_fed(
    action: Action,
    args: &[&str],
    feed: Feed,
    log: impl FnMut(String),
) -> Result<(), String> {
    let mut cmd = if unsafe { libc::geteuid() } == 0 {
        let mut cmd = Command::new(args[0]);
        cmd.args(&args[1..]);
        cmd
    } else {
        let mut cmd = Command::new("/usr/bin/sudo");
        if PANEL.get().is_some() {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            // -k scopes approval to this command. Do not refresh a shared timestamp.
            cmd.env("SUDO_ASKPASS", exe)
                .args(["-A", "-k", "-p"])
                .arg(format!("{PREFIX}{}", std::process::id()));
        } else {
            cmd.arg("-n");
        }
        cmd.arg("--").args(args);
        cmd
    };
    cmd.env("LC_ALL", "C");
    run_logged(action, &mut cmd, feed, log)
}

/// Read one of a child's pipes on a thread, a line at a time, onto a shared channel.
///
/// Generic because stdout and stderr are different types and this is the same job
/// twice.
fn pump<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
    is_err: bool,
    tx: &std::sync::mpsc::Sender<(bool, String)>,
) {
    let Some(pipe) = pipe else { return };
    let tx = tx.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if tx.send((is_err, line)).is_err() {
                return;
            }
        }
    });
}

/// Run a command, passing each output line to `log`, and fail on a non-zero exit.
fn run_logged(
    action: Action,
    cmd: &mut Command,
    feed: Feed,
    mut log: impl FnMut(String),
) -> Result<(), String> {
    let stdin = if feed.stdin.is_some() { Stdio::piped() } else { Stdio::null() };
    cmd.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, job) = Running::spawn(action, cmd, feed.answer)
        // Name the program. Without it a missing curl or an unavailable sudo reads
        // as "cannot start: No such file or directory (os error 2)" on a log screen
        // with no other context, which says nothing about what to install.
        .map_err(|e| format!("cannot start {}: {e}", cmd.get_program().to_string_lossy()))?;

    // Both pipes, on threads of their own, onto one channel. stderr is where the
    // interesting output is: apt reports its problems there, so collecting it to
    // print at the end left the screen still for the length of an install. A reader
    // per pipe also means neither can fill and block the other.
    let (tx, lines) = std::sync::mpsc::channel::<(bool, String)>();
    pump(child.stdout.take(), false, &tx);
    pump(child.stderr.take(), true, &tx);
    // On a thread too: sudo may hold it unread until the password is taken.
    if let (Some(mut pipe), Some(data)) = (child.stdin.take(), feed.stdin) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    // The loop below ends when every sender is gone, so this one cannot be held.
    drop(tx);

    // The last of stderr, for the message a failure ends with.
    const TAIL: usize = 20;
    let mut tail: Vec<String> = Vec::new();
    for (is_err, line) in lines {
        if is_err && line.trim() == "Sorry, try again." {
            // PAM sends the next askpass separately. Keep the checking screen
            // visible between them, and keep authentication out of the apt log.
            continue;
        }
        job.output();
        if line.trim().is_empty() {
            continue;
        }
        if is_err {
            if tail.len() == TAIL {
                tail.remove(0);
            }
            tail.push(line.clone());
        }
        log(line);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    job.finish(if status.success() {
        Ok(())
    } else {
        Err(tail
            .iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| format!("exited with {status}")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A program that is not there says which one, since the log screen is all
    /// the context there is.
    #[test]
    fn a_missing_program_is_named() {
        let mut log = |_: String| {};
        let err = run_logged(
            crate::admin::Action::Install,
            &mut Command::new("definitely-not-a-program"),
            Feed::default(),
            &mut log,
        )
        .expect_err("it cannot start");
        assert!(err.starts_with("cannot start definitely-not-a-program:"), "{err}");
    }
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    #[test]
    fn rejects_unrelated_local_process() {
        listen().unwrap();
        let mut client = UnixStream::connect_addr(&address(std::process::id()).unwrap()).unwrap();
        assert!(poll().is_none());
        assert_eq!(client.read(&mut [0]).unwrap(), 0);
        assert!(askpass("not an askpass request").is_none());
    }

    #[test]
    fn only_the_waiting_helper_receives_the_answer() {
        let (socket, mut helper) = UnixStream::pair().unwrap();
        let mut request = Request { socket, pid: 0, action: Action::Install, retry: false };
        let mut draft = String::from("sample");
        assert!(request.pending());
        request.submit(&mut draft);
        assert!(draft.is_empty());
        let mut reply = String::new();
        helper.read_to_string(&mut reply).unwrap();
        assert_eq!(reply, "sample");
        helper.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(!request.pending());
    }

    #[test]
    fn cancellation_closes_the_pipe_and_suppresses_sudo_diagnostics() {
        let (socket, mut helper) = UnixStream::pair().unwrap();
        let (mut child, job) =
            Running::spawn(Action::Install, &mut Command::new("/usr/bin/true"), None).unwrap();
        let request = Request { socket, pid: job.0, action: Action::Install, retry: true };
        request.cancel();
        drop(request);
        assert_eq!(helper.read(&mut [0]).unwrap(), 0);
        child.wait().unwrap();
        assert_eq!(job.finish(Err("sudo: a password is required".into())), Err(CANCELLED.into()));
    }
}
