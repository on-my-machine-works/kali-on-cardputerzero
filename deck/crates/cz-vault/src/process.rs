//! Runs `cryptsetup` and the other tools. Secrets reach them through a pipe only.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use cz_os::child;

use super::config::Env;
use super::error::{refused, Error, Result};
use super::secret::Secret;
use super::sys;

const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

pub struct Done {
    /// The exit status, or minus the signal that ended the program.
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Done {
    pub fn checked(self, what: &str) -> Result<String> {
        if self.code == 0 {
            return Ok(String::from_utf8_lossy(&self.stdout).trim().to_string());
        }
        let text = String::from_utf8_lossy(&self.stderr);
        let why = text.trim().lines().last().map(str::to_string);
        refused(format!(
            "{what}: {}",
            why.unwrap_or_else(|| format!("status {}", self.code))
        ))
    }
}

fn command(env: &Env, argv: &[OsString]) -> Command {
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        // Ctrl+C in a terminal goes to a whole group. Only this program may decide to stop.
        .process_group(0)
        .env_clear()
        .env("PATH", PATH)
        .env("LC_ALL", "C")
        .envs(env.all().iter().map(|(k, v)| (k, v)));
    command
}

fn argv<S: AsRef<OsStr>>(args: &[S]) -> Vec<OsString> {
    args.iter().map(|a| a.as_ref().to_owned()).collect()
}

/// `keys` are at most two: the first is the standard input, and the second is a pipe that
/// the program opens by the name in its last argument.
pub fn run<S: AsRef<OsStr>>(env: &Env, args: &[S], keys: &[&Secret]) -> Result<Done> {
    let done = run_for(env, args, keys, None)?;
    Ok(done.expect("there is no time limit"))
}

/// `None` when the program was still running after `limit`. It is killed then.
pub fn run_for<S: AsRef<OsStr>>(
    env: &Env,
    args: &[S],
    keys: &[&Secret],
    limit: Option<Duration>,
) -> Result<Option<Done>> {
    let mut argv = argv(args);
    let second = keys.get(1).map(|key| filled_pipe(key)).transpose()?;
    if let Some(pipe) = &second {
        argv.push(format!("/dev/fd/{}", pipe.as_raw_fd()).into());
    }
    let mut command = command(env, &argv);
    command
        .stdin(if keys.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut running = Running::spawn(command, &argv[0])?;
    drop(second);
    if let (Some(key), Some(stdin)) = (keys.first(), running.0.stdin.take()) {
        // A program that ended early says why in its error output.
        let _ = sys::write_all(stdin.as_raw_fd(), key.bytes());
    }
    let mut out = [Vec::new(), Vec::new()];
    let Some(code) = child::wait(&mut running.0, &mut out, limit)? else {
        return Ok(None);
    };
    let [stdout, stderr] = out;
    Ok(Some(Done {
        code,
        stdout,
        stderr,
    }))
}

/// Runs a program with no input or output. `false` when it fails, or runs longer than `limit`.
/// A stop signal leaves it running: `cz-boot-stock` cut short can leave a card that does not boot.
pub fn quiet(env: &Env, args: &[OsString], limit: Duration) -> Result<bool> {
    let mut command = command(env, args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut running) = Running::spawn(command, &args[0]) else {
        return Ok(false);
    };
    match child::wait(&mut running.0, &mut Default::default(), Some(limit)) {
        Ok(code) => Ok(code == Some(0)),
        Err(cz_os::Error::Stopped) => {
            std::mem::forget(running);
            Err(Error::Stopped)
        }
        Err(_) => Ok(false),
    }
}

/// A child inherits the end that is returned.
fn filled_pipe(key: &Secret) -> Result<OwnedFd> {
    let mut fds = [0; 2];
    // SAFETY: two new descriptors, each with one owner here.
    let (r, w) = unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    };
    sys::write_all(w.as_raw_fd(), key.bytes())?;
    // SAFETY: plain values.
    unsafe { libc::fcntl(r.as_raw_fd(), libc::F_SETFD, 0) };
    Ok(r)
}

/// A child that does not outlive an error.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Running {
    fn spawn(mut command: Command, program: &OsStr) -> Result<Self> {
        match command.spawn() {
            Ok(child) => Ok(Self(child)),
            Err(e) => Err(super::error::os_error(
                e.raw_os_error().unwrap_or(libc::EIO),
                &sys::cstr(program)?,
            )),
        }
    }
}

/// Splits a command like a POSIX shell. `None` when a quote is not closed.
pub fn split_words(text: &str) -> Option<Vec<OsString>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => words.extend(word.take().map(OsString::from)),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\') => word.push(c),
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_default().push(chars.next()?),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word.map(OsString::from));
    Some(words)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn sh(script: &str, keys: &[&Secret], limit: Option<Duration>) -> Result<Option<Done>> {
        run_for(&Env::default(), &["sh", "-c", script, "sh"], keys, limit)
    }

    #[test]
    fn secrets_reach_a_program_only_through_a_pipe() {
        let (old, new) = (
            Secret::from(&b"old pass"[..]),
            Secret::from(&b"new pass"[..]),
        );
        let done = sh(
            r#"case "$*" in *pass*) exit 9;; esac; cat; printf ' '; cat "$1"; env >&2"#,
            &[&old, &new],
            None,
        );
        let done = done.unwrap().unwrap();
        assert_eq!(
            (done.code, done.stdout.as_slice()),
            (0, &b"old pass new pass"[..])
        );
        let env = String::from_utf8(done.stderr).unwrap();
        assert!(!env.contains("pass"), "{env}");
        assert!(
            env.contains("LC_ALL=C\n") && env.contains(&format!("PATH={PATH}\n")),
            "{env}"
        );
        assert!(
            !env.contains("CARGO"),
            "the environment of the caller stays out: {env}"
        );
    }

    #[test]
    fn a_program_over_its_time_is_killed() {
        let start = Instant::now();
        assert!(sh("exec sleep 20", &[], Some(Duration::from_millis(100)))
            .unwrap()
            .is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_failure_is_told_with_the_last_line_or_the_status() {
        let why = |script| {
            let done = sh(script, &[], None).unwrap().unwrap();
            done.checked("cannot do it").unwrap_err().to_string()
        };
        assert_eq!(
            why("echo one >&2; echo two >&2; exit 1"),
            "cannot do it: two"
        );
        assert_eq!(why("exit 4"), "cannot do it: status 4");
        assert_eq!(why("kill -9 $$"), "cannot do it: status -9");
        let gone = run(&Env::default(), &["cz-no-such-program"], &[]);
        assert_eq!(gone.err().and_then(|e| e.errno()), Some(libc::ENOENT));
    }

    #[test]
    fn a_command_is_split_like_in_a_shell() {
        let words = |text| split_words(text).map(|w| w.into_iter().collect::<Vec<_>>());
        for (text, want) in [
            ("", &[][..]),
            ("  /bin/true  ", &["/bin/true"]),
            ("'/a b/c' on", &["/a b/c", "on"]),
            (r#"x "a \"b\" \c" d\ e "#, &["x", r#"a "b" \c"#, "d e"]),
            ("a '' b", &["a", "", "b"]),
        ] {
            assert_eq!(words(text).unwrap(), want, "{text:?}");
        }
        assert!(split_words("'open").is_none());
        assert!(split_words("\"open").is_none());
    }
}
