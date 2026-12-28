//! Process supervision: spawn inside a cgroup scope, stream lines, reap the
//! whole process group on kill/shutdown.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::fixture;

/// Limits for each tool. The device starts with `cgroup_disable=memory`, so only the CPU limit works there.
pub const MEMORY_MAX: &str = "96M";
pub const CPU_QUOTA: &str = "80%";
/// Total time [`shutdown`] / [`Job::kill`] may take.
pub const KILL_BUDGET: Duration = Duration::from_millis(300);

/// What to run.
#[derive(Clone, Debug)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    /// Fixture file (in `CZ_FIXTURE_DIR`) replayed instead of running.
    pub fixture: Option<String>,
    /// Delay between replayed fixture lines (None = `CZ_FIXTURE_PACE_MS`).
    pub fixture_pace: Option<Duration>,
    pub memory_max: String,
    pub cpu_quota: String,
    /// Wrap in `systemd-run --user --scope` when available.
    pub scope: bool,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// Files removed when the job exits or the app shuts down.
    pub temp_paths: Vec<PathBuf>,
    /// The job that has to be gone first.
    pub after: Option<Ending>,
}

impl Spec {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            fixture: None,
            fixture_pace: None,
            memory_max: MEMORY_MAX.into(),
            cpu_quota: CPU_QUOTA.into(),
            scope: true,
            env: Vec::new(),
            cwd: None,
            temp_paths: Vec::new(),
            after: None,
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, a: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(a.into_iter().map(Into::into));
        self
    }

    pub fn fixture(mut self, name: impl Into<String>) -> Self {
        self.fixture = Some(name.into());
        self
    }

    pub fn pace(mut self, d: Duration) -> Self {
        self.fixture_pace = Some(d);
        self
    }

    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    pub fn temp(mut self, p: impl Into<PathBuf>) -> Self {
        self.temp_paths.push(p.into());
        self
    }

    /// Start only when `ending` is gone, for tools that use the same device.
    pub fn after(mut self, ending: Option<Ending>) -> Self {
        self.after = ending;
        self
    }

    /// Run without the systemd scope (e.g. for `sudo -n` helpers that set
    /// up their own limits).
    pub fn no_scope(mut self) -> Self {
        self.scope = false;
        self
    }

    /// The command line as a user would type it (for previews/logs).
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(shell_quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Full argv actually executed, given whether a scope is used.
    pub fn argv(&self, with_scope: bool) -> Vec<String> {
        let mut v = Vec::new();
        if with_scope {
            v.extend(
                [
                    "systemd-run",
                    "--user",
                    "--scope",
                    "--quiet",
                    "--collect",
                    "-p",
                    &format!("MemoryMax={}", self.memory_max),
                    "-p",
                    &format!("CPUQuota={}", self.cpu_quota),
                    "--",
                ]
                .iter()
                .map(|s| s.to_string()),
            );
        }
        v.push(self.program.clone());
        v.extend(self.args.iter().cloned());
        v
    }
}

/// Quote one word for display.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@%+".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// One thing a job did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The process (or fixture replay) started; `scoped` = inside a cgroup scope.
    Started { pid: Option<u32>, scoped: bool },
    /// One stdout line (no trailing newline).
    Line(String),
    /// One stderr line.
    Stderr(String),
    /// Exit code (None = killed by a signal or failed to start).
    Exit(Option<i32>),
}

struct Entry {
    pgid: Arc<AtomicI32>,
    cancel: Arc<AtomicBool>,
}

fn registry() -> &'static Mutex<HashMap<u64, Entry>> {
    static R: OnceLock<Mutex<HashMap<u64, Entry>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn temps() -> &'static Mutex<Vec<PathBuf>> {
    static T: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(Vec::new()))
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Remove `path` (file or directory) at shutdown.
pub fn register_temp(path: impl Into<PathBuf>) {
    if let Ok(mut t) = temps().lock() {
        t.push(path.into());
    }
}

fn remove_path(p: &PathBuf) {
    if p.is_dir() {
        let _ = std::fs::remove_dir_all(p);
    } else {
        let _ = std::fs::remove_file(p);
    }
}

/// Process-group ids of every live job.
pub fn running_pgids() -> Vec<i32> {
    registry()
        .lock()
        .map(|r| {
            r.values()
                .map(|e| e.pgid.load(Ordering::SeqCst))
                .filter(|&p| p > 0)
                .collect()
        })
        .unwrap_or_default()
}

fn group_alive(pgid: i32) -> bool {
    pgid > 0 && unsafe { libc::kill(-pgid, 0) } == 0
}

/// SIGTERM the groups, wait until gone or `budget` nearly spent, SIGKILL the rest.
fn reap_groups(pgids: &[i32], budget: Duration) {
    let start = Instant::now();
    for &g in pgids {
        if g > 0 {
            unsafe { libc::kill(-g, libc::SIGTERM) };
        }
    }
    let term_window = budget.saturating_sub(Duration::from_millis(60));
    while start.elapsed() < term_window && pgids.iter().any(|&g| group_alive(g)) {
        std::thread::sleep(Duration::from_millis(5));
    }
    for &g in pgids {
        if group_alive(g) {
            unsafe { libc::kill(-g, libc::SIGKILL) };
        }
    }
    while start.elapsed() < budget && pgids.iter().any(|&g| group_alive(g)) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Kill every job's process group (300 ms budget) and delete temp files.
/// Called from `cz_kit::shutdown::on_exit` and safe from any thread.
pub fn shutdown() {
    let entries: Vec<(Arc<AtomicI32>, Arc<AtomicBool>)> = registry()
        .lock()
        .map(|r| {
            r.values()
                .map(|e| (e.pgid.clone(), e.cancel.clone()))
                .collect()
        })
        .unwrap_or_default();
    for (_, c) in &entries {
        c.store(true, Ordering::SeqCst);
    }
    let pgids: Vec<i32> = entries
        .iter()
        .map(|(p, _)| p.load(Ordering::SeqCst))
        .filter(|&p| p > 0)
        .collect();
    reap_groups(&pgids, KILL_BUDGET);
    let paths: Vec<PathBuf> = temps()
        .lock()
        .map(|mut t| std::mem::take(&mut *t))
        .unwrap_or_default();
    for p in &paths {
        remove_path(p);
    }
}

/// A job that [`Job::end`] told to stop.
#[derive(Clone, Debug)]
pub struct Ending(Arc<AtomicBool>);

impl Ending {
    /// Synchronously wait for the departing job's process group to exit before
    /// handing off an exclusive USB/hardware device to another tool or terminal.
    pub fn wait(&self) {
        let start = Instant::now();
        while !self.0.load(Ordering::SeqCst) && start.elapsed() < 3 * KILL_BUDGET {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    async fn gone(&self) {
        // The job that ends has KILL_BUDGET twice: for its group, and for what is left of it.
        let start = Instant::now();
        while !self.0.load(Ordering::SeqCst) && start.elapsed() < 3 * KILL_BUDGET {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// Handle on a running job. Dropping it kills the job's process group.
pub struct Job {
    id: u64,
    pgid: Arc<AtomicI32>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    command: String,
}

impl Job {
    /// The command line (for the preview banner / logs).
    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn is_running(&self) -> bool {
        !self.done.load(Ordering::SeqCst)
    }

    pub fn pgid(&self) -> Option<i32> {
        Some(self.pgid.load(Ordering::SeqCst)).filter(|&p| p > 0)
    }

    /// Ask the tool to stop (SIGTERM to its group) and escalate to SIGKILL
    /// within 300 ms. Blocks at most [`KILL_BUDGET`].
    pub fn kill(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(g) = self.pgid() {
            reap_groups(&[g], KILL_BUDGET);
        }
    }

    /// Kill the job without waiting for it, on a key press for example. The next job on the same
    /// device waits instead, with [`Spec::after`].
    pub fn end(self) -> Ending {
        let ending = Ending(self.done.clone());
        self.cancel.store(true, Ordering::SeqCst);
        std::thread::spawn(move || drop(self));
        ending
    }

    /// Send a signal to the group without waiting (e.g. SIGINT so nmap
    /// flushes its XML footer, or SIGSTOP/SIGCONT to pause).
    pub fn signal(&self, sig: i32) {
        if let Some(g) = self.pgid() {
            unsafe { libc::kill(-g, sig) };
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.is_running() {
            self.kill();
        }
        if let Ok(mut r) = registry().lock() {
            r.remove(&self.id);
        }
    }
}

fn scope_probe_result() -> &'static OnceLock<bool> {
    static S: OnceLock<bool> = OnceLock::new();
    &S
}

/// Real `/run/user/<uid>` directory holding `systemd/private` or `bus`, even
/// when `czctl` overrides `XDG_RUNTIME_DIR` to a private Wayland directory.
fn user_runtime_dir() -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let canonical = PathBuf::from(format!("/run/user/{uid}"));
    if canonical.join("systemd/private").exists() || canonical.join("bus").exists() {
        return Some(canonical);
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.join("systemd/private").exists() || d.join("bus").exists())
}

/// Can we use `systemd-run --user --scope`? `CZ_RUNNER_SCOPE=0|1` forces it.
async fn scope_available() -> bool {
    if let Some(v) = scope_probe_result().get() {
        return *v;
    }
    let ok = match std::env::var("CZ_RUNNER_SCOPE").ok().as_deref() {
        Some("0") | Some("off") | Some("no") => false,
        Some("1") | Some("on") | Some("yes") => true,
        _ => match (
            user_runtime_dir(),
            std::path::Path::new("/run/systemd/system").exists(),
        ) {
            (Some(rt), true) => {
                let mut probe = Command::new("systemd-run");
                probe
                    .args([
                        "--user",
                        "--scope",
                        "--quiet",
                        "--collect",
                        "-p",
                        "MemoryMax=96M",
                        "--",
                        "true",
                    ])
                    .env("XDG_RUNTIME_DIR", &rt)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() && rt.join("bus").exists()
                {
                    probe.env(
                        "DBUS_SESSION_BUS_ADDRESS",
                        format!("unix:path={}/bus", rt.display()),
                    );
                }
                tokio::time::timeout(Duration::from_secs(3), probe.status())
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .map(|s| s.success())
                    .unwrap_or(false)
            }
            _ => false,
        },
    };
    let _ = scope_probe_result().set(ok);
    ok
}

/// Start `spec`; `on_event` runs on the runner thread for every event, the
/// last one always being [`Event::Exit`].
pub fn spawn(spec: Spec, on_event: impl FnMut(Event) + Send + 'static) -> Job {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let pgid = Arc::new(AtomicI32::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    if let Ok(mut r) = registry().lock() {
        r.insert(
            id,
            Entry {
                pgid: pgid.clone(),
                cancel: cancel.clone(),
            },
        );
    }
    let job = Job {
        id,
        pgid: pgid.clone(),
        cancel: cancel.clone(),
        done: done.clone(),
        command: spec.display(),
    };
    crate::rt::spawn(run(spec, on_event, pgid, cancel, done, id));
    job
}

async fn run(
    spec: Spec,
    mut on_event: impl FnMut(Event) + Send + 'static,
    pgid: Arc<AtomicI32>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    id: u64,
) {
    // Also for a job that was cancelled by now: the next one waits only for this one.
    if let Some(ending) = &spec.after {
        ending.gone().await;
    }
    let code = if let Some(dir) = fixture::fixture_dir() {
        replay(&spec, &dir, &mut on_event, &cancel).await
    } else {
        execute(&spec, &mut on_event, &pgid, &cancel).await
    };
    for p in &spec.temp_paths {
        remove_path(p);
    }
    pgid.store(0, Ordering::SeqCst);
    done.store(true, Ordering::SeqCst);
    if let Ok(mut r) = registry().lock() {
        r.remove(&id);
    }
    on_event(Event::Exit(code));
}

async fn replay(
    spec: &Spec,
    dir: &std::path::Path,
    on_event: &mut (impl FnMut(Event) + Send),
    cancel: &AtomicBool,
) -> Option<i32> {
    let Some(name) = &spec.fixture else {
        on_event(Event::Stderr(format!(
            "cz-runner: no fixture for `{}` in fixture mode",
            spec.display()
        )));
        return Some(127);
    };
    let path = dir.join(name);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(t) => t,
        Err(e) => {
            on_event(Event::Stderr(format!(
                "cz-runner: fixture {}: {e}",
                path.display()
            )));
            return Some(127);
        }
    };
    on_event(Event::Started {
        pid: None,
        scoped: false,
    });
    let pace = spec.fixture_pace.unwrap_or_else(fixture::default_pace);
    for line in text.lines() {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        on_event(Event::Line(line.to_string()));
        if !pace.is_zero() {
            tokio::time::sleep(pace).await;
        }
    }
    Some(0)
}

async fn execute(
    spec: &Spec,
    on_event: &mut (impl FnMut(Event) + Send),
    pgid: &AtomicI32,
    cancel: &AtomicBool,
) -> Option<i32> {
    if cancel.load(Ordering::SeqCst) {
        return None;
    }
    let scoped = spec.scope && scope_available().await;
    let argv = spec.argv(scoped);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    if scoped {
        if let Some(rt) = user_runtime_dir() {
            cmd.env("XDG_RUNTIME_DIR", &rt);
            if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() && rt.join("bus").exists() {
                cmd.env(
                    "DBUS_SESSION_BUS_ADDRESS",
                    format!("unix:path={}/bus", rt.display()),
                );
            }
        }
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    if let Some(d) = &spec.cwd {
        cmd.current_dir(d);
    }
    unsafe {
        cmd.pre_exec(|| {
            // Die with the UI even if it is SIGKILLed, bias kernel/earlyoom
            // toward reaping runaway CLI workers before czctl or the GUI, and
            // start with a clean signal mask.
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGTERM as libc::c_ulong,
                0,
                0,
                0,
            );
            let oom_fd = libc::open(
                c"/proc/self/oom_score_adj".as_ptr(),
                libc::O_WRONLY | libc::O_CLOEXEC,
            );
            if oom_fd >= 0 {
                let _ = libc::write(oom_fd, b"500".as_ptr().cast(), 3);
                libc::close(oom_fd);
            }
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            on_event(Event::Stderr(format!("cz-runner: {}: {e}", argv[0])));
            return None;
        }
    };
    let pid = child.id();
    if let Some(p) = pid {
        pgid.store(p as i32, Ordering::SeqCst);
    }
    on_event(Event::Started { pid, scoped });
    if cancel.load(Ordering::SeqCst) {
        if let Some(p) = pid {
            reap_groups(&[p as i32], KILL_BUDGET);
        }
    }

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut out_lines = stdout.map(|s| BufReader::new(s).lines());
    let mut err_lines = stderr.map(|s| BufReader::new(s).lines());
    let mut status = None;
    loop {
        tokio::select! {
            l = async { out_lines.as_mut().unwrap().next_line().await }, if out_lines.is_some() => {
                match l {
                    Ok(Some(line)) => on_event(Event::Line(line)),
                    _ => out_lines = None,
                }
            }
            l = async { err_lines.as_mut().unwrap().next_line().await }, if err_lines.is_some() => {
                match l {
                    Ok(Some(line)) => on_event(Event::Stderr(line)),
                    _ => err_lines = None,
                }
            }
            s = child.wait(), if status.is_none() => {
                status = Some(s);
            }
        }
        if status.is_some() && out_lines.is_none() && err_lines.is_none() {
            break;
        }
        // The tool exited but a grandchild still holds the pipes open: stop
        // waiting for EOF and reap the group.
        if status.is_some() && cancel.load(Ordering::SeqCst) {
            break;
        }
    }
    let pg = pgid.load(Ordering::SeqCst);
    if group_alive(pg) {
        reap_groups(&[pg], KILL_BUDGET);
    }
    match status {
        Some(Ok(s)) => s.code(),
        _ => None,
    }
}

/// Everything a short command printed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
}

impl Collected {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// Run `spec` to completion and hand the whole output to `on_done` (on the
/// runner thread). Returns the [`Job`] so the caller can cancel it.
pub fn collect(spec: Spec, on_done: impl FnOnce(Collected) + Send + 'static) -> Job {
    let mut acc = Collected::default();
    let mut on_done = Some(on_done);
    spawn(spec, move |ev| match ev {
        Event::Line(l) => {
            acc.stdout.push_str(&l);
            acc.stdout.push('\n');
        }
        Event::Stderr(l) => {
            acc.stderr.push_str(&l);
            acc.stderr.push('\n');
        }
        Event::Exit(code) => {
            acc.code = code;
            if let Some(f) = on_done.take() {
                f(std::mem::take(&mut acc));
            }
        }
        Event::Started { .. } => {}
    })
}

/// Blocking convenience for tests/tools: run and wait (with timeout).
pub fn collect_blocking(spec: Spec, timeout: Duration) -> io::Result<Collected> {
    let (tx, rx) = std::sync::mpsc::channel();
    let job = collect(spec, move |c| {
        let _ = tx.send(c);
    });
    let r = rx
        .recv_timeout(timeout)
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "cz-runner: timeout"));
    drop(job);
    r
}
