//! Runs other programs.

use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::device::Device;
use super::error::{on, Result};
use super::signals;

/// Tools write their errors in English then, and some of them are read here.
pub const ENGLISH: [(&str, &str); 1] = [("LC_ALL", "C")];
const LAST_WORDS: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Program<'a> {
    pub argv: &'a [&'a str],
    pub input: Option<&'a str>,
    pub limit: Option<Duration>,
    pub env: &'a [(&'a str, &'a str)],
    /// Time to clean up between SIGTERM and SIGKILL, when it is not one second.
    pub last_words: Option<Duration>,
}

#[derive(Debug)]
pub struct Done {
    /// The exit status, minus the signal that ended the program, or `None` when it ran too long.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Done {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn why(&self) -> String {
        let errors = String::from_utf8_lossy(&self.stderr);
        let text = self.text();
        match (errors.trim(), text.trim(), self.code) {
            ("", "", None) => "it took too long".into(),
            ("", "", Some(code)) => format!("exit code {code}"),
            ("", text, _) => text.into(),
            (errors, _, _) => errors.into(),
        }
    }
}

impl Device {
    pub fn run(&self, program: &Program) -> Result<Done> {
        let mut command = self.command(program.argv[0], program.env);
        command
            .args(&program.argv[1..])
            .stdin(if program.input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = Running {
            child: command.spawn().map_err(on(program.argv[0].as_ref()))?,
            last_words: program.last_words.unwrap_or(LAST_WORDS),
        };
        if let (Some(input), Some(mut stdin)) = (program.input, child.child.stdin.take()) {
            // A program that ended early says why in its error output.
            let _ = stdin.write_all(input.as_bytes());
        }
        let mut done = Done {
            code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        done.code = child.wait(&mut [&mut done.stdout, &mut done.stderr], program.limit)?;
        Ok(done)
    }

    /// For programs that only show something, or whose failure does not matter. `None` when the
    /// program is not there.
    pub fn ask(&self, argv: &[&str]) -> Option<Done> {
        let program = Program {
            argv,
            env: &ENGLISH,
            ..Program::default()
        };
        signals::uninterrupted(|| self.run(&program)).ok()
    }

    /// Ctrl+C in a terminal goes to a whole group. Only `cz-tunnel` may decide to stop.
    pub fn command(&self, program: &str, env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(program);
        command
            .process_group(0)
            .env_clear()
            .envs(self.environment())
            .envs(env.iter().copied());
        command
    }
}

/// A child that does not outlive an error, with everything that it started.
struct Running {
    child: Child,
    last_words: Duration,
}

impl Drop for Running {
    fn drop(&mut self) {
        let has_ended = |child: &mut Child| matches!(child.try_wait(), Ok(Some(_)));
        if has_ended(&mut self.child) {
            return;
        }
        let group = -(self.child.id() as libc::pid_t);
        // SAFETY: plain values. The child leads this group, and it is not reaped yet.
        unsafe { libc::kill(group, libc::SIGTERM) };
        let end = Instant::now() + self.last_words;
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
            if has_ended(&mut self.child) {
                return;
            }
        }
        // SAFETY: as above.
        unsafe { libc::kill(group, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

impl Running {
    fn wait(
        &mut self,
        out: &mut [&mut Vec<u8>; 2],
        limit: Option<Duration>,
    ) -> Result<Option<i32>> {
        let mut pipes = [
            self.child.stdout.take().map(OwnedFd::from),
            self.child.stderr.take().map(OwnedFd::from),
        ];
        let until = limit.map(|t| Instant::now() + t);
        // SAFETY: plain values, and the new descriptor has no other owner.
        let exit = unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, self.child.id(), 0) as RawFd;
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
        };
        loop {
            let ended = self.child.try_wait()?;
            read_ready(&mut pipes, out)?;
            if let Some(status) = ended {
                let signal = || -status.signal().unwrap_or(1);
                return Ok(Some(status.code().unwrap_or_else(signal)));
            }
            let now = Instant::now();
            if until.is_some_and(|t| now >= t) {
                return Ok(None);
            }
            let fds = pipes.iter().chain([&exit]).flatten();
            let fds: Vec<_> = fds.map(|p| p.as_raw_fd()).collect();
            let look_again = exit.is_none().then(|| now + Duration::from_millis(5));
            signals::poll(&fds, [until, look_again].into_iter().flatten().min())?;
        }
    }
}

/// Takes what is there now. A pipe can stay open in a program that the child left running.
fn read_ready(pipes: &mut [Option<OwnedFd>; 2], out: &mut [&mut Vec<u8>; 2]) -> Result<()> {
    let mut buf = [0u8; 4096];
    for (slot, out) in pipes.iter_mut().zip(out) {
        while let Some(pipe) = slot {
            let mut ready = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid entry, and no wait.
            if unsafe { libc::poll(&mut ready, 1, 0) } != 1 {
                break;
            }
            // SAFETY: the buffer is valid for its length, and the descriptor is open.
            let n = unsafe { libc::read(ready.fd, buf.as_mut_ptr().cast(), buf.len()) };
            match usize::try_from(n) {
                Ok(0) => *slot = None,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(e.into());
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str, limit: Option<Duration>) -> Result<Done> {
        let device = Device::new([("PATH", "/usr/bin:/bin"), ("KEPT", "1")]);
        device.run(&Program {
            argv: &["/bin/sh", "-c", script],
            input: Some("rules"),
            limit,
            env: &ENGLISH,
            ..Program::default()
        })
    }

    #[test]
    fn a_program_gets_its_input_and_the_environment() {
        let done = sh("cat; echo \" $KEPT $LC_ALL $HOME\"", None).unwrap();
        assert!(done.ok());
        assert_eq!(done.text(), "rules 1 C \n");
    }

    #[test]
    fn long_output_on_both_pipes_does_not_block() {
        let script = "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2; exit 3";
        let done = sh(script, None).unwrap();
        assert_eq!(
            (done.code, done.stdout.len(), done.stderr.len()),
            (Some(3), 300_000, 300_000)
        );
    }

    #[test]
    fn a_failure_says_why() {
        let why = |script| sh(script, None).unwrap().why();
        assert_eq!(why("echo out; echo error >&2; exit 1"), "error");
        assert_eq!(why("echo out; exit 1"), "out");
        assert_eq!(why("exit 4"), "exit code 4");
        assert_eq!(why("kill -9 $$"), "exit code -9");
    }

    #[test]
    fn a_program_over_its_time_ends_with_its_children() {
        let start = Instant::now();
        let done = sh(
            "echo $$; sleep 20 & sleep 20",
            Some(Duration::from_millis(200)),
        )
        .unwrap();
        assert_eq!(done.code, None);
        assert!(start.elapsed() < Duration::from_secs(5));
        let group: libc::pid_t = done.text().trim().parse().unwrap();
        for _ in 0..100 {
            // SAFETY: plain values. Signal 0 only looks for the group.
            if unsafe { libc::kill(-group, 0) } != 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("a child is still running");
    }

    #[test]
    fn a_program_that_is_left_in_the_background_does_not_block() {
        let start = Instant::now();
        let done = sh("sleep 3 & echo ready", None).unwrap();
        assert_eq!(done.text(), "ready\n");
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
