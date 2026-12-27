//! Runs other programs.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cz_os::{child, signals};

use super::device::Device;
use super::error::{on, Result};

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
        let mut running = Running {
            child: command.spawn().map_err(on(program.argv[0].as_ref()))?,
            last_words: program.last_words.unwrap_or(LAST_WORDS),
        };
        if let (Some(input), Some(mut stdin)) = (program.input, running.child.stdin.take()) {
            // A program that ended early says why in its error output.
            let _ = stdin.write_all(input.as_bytes());
        }
        let mut out = [Vec::new(), Vec::new()];
        let code = child::wait(&mut running.child, &mut out, program.limit)?;
        let [stdout, stderr] = out;
        Ok(Done {
            code,
            stdout,
            stderr,
        })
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
}
