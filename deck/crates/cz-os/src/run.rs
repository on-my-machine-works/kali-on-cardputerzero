//! Runs the programs of the system.

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use super::{child, out};

/// English output, because some of it is read here, and names in UTF-8.
pub fn command(argv: &[&str]) -> Command {
    let mut command = Command::new(argv[0]);
    command
        .args(&argv[1..])
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null());
    command
}

fn succeeds(command: &mut Command) -> bool {
    command.status().is_ok_and(|status| status.success())
}

pub fn quiet(argv: &[&str]) -> bool {
    succeeds(command(argv).stdout(Stdio::null()).stderr(Stdio::null()))
}

/// Only its errors are shown.
pub fn checked(argv: &[&str]) -> bool {
    succeeds(command(argv).stdout(Stdio::null()))
}

pub fn quiet_for(argv: &[&str], limit: Duration) -> bool {
    let mut command = command(argv);
    let started = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let Ok(mut running) = started else {
        return false;
    };
    let code = child::wait(&mut running, &mut Default::default(), Some(limit));
    if !matches!(code, Ok(Some(_))) {
        let _ = running.kill();
        let _ = running.wait();
    }
    matches!(code, Ok(Some(0)))
}

/// What a program writes, also when it fails. Its errors are dropped.
pub fn output(argv: &[&str]) -> Option<String> {
    let done = command(argv).stderr(Stdio::null()).output().ok()?;
    Some(String::from_utf8_lossy(&done.stdout).into_owned())
}

pub fn feed(command: &mut Command, input: &str) -> bool {
    let started = command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn();
    let Ok(mut running) = started else {
        let name = command.get_program().display();
        out::error(format!("{name} is missing"));
        return false;
    };
    if let Some(mut stdin) = running.stdin.take() {
        // A program that ended early says why in its error output.
        let _ = stdin.write_all(input.as_bytes());
    }
    running.wait().is_ok_and(|status| status.success())
}

/// Starts `program` again as root. `sudo` has rules for the names of the tools, so it must be
/// the path in `sudoers`, and never the file that runs. This only returns when it fails.
pub fn as_root(program: &str, args: &[OsString]) -> ExitCode {
    let why = Command::new("sudo").arg(program).args(args).exec();
    out::error(format!(
        "Run it as root: sudo {program} ({})",
        super::plain(&why)
    ));
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_program_tells_if_it_worked() {
        let sh = |script| ["/bin/sh", "-c", script];
        assert!(quiet(&sh("exit 0")) && !quiet(&sh("exit 3")) && !quiet(&["/no/program"]));
        assert_eq!(output(&sh("echo $LC_ALL; exit 1")).unwrap(), "C.UTF-8\n");
        assert_eq!(output(&["/no/program"]), None);
        assert!(feed(&mut command(&sh("test \"$(cat)\" = rules")), "rules"));
        assert!(!feed(
            &mut command(&sh("exec <&-; exit 1")),
            &"x".repeat(200_000)
        ));
    }

    #[test]
    fn a_program_over_its_time_is_killed() {
        let start = Instant::now();
        let limit = Duration::from_millis(100);
        assert!(!quiet_for(&["/bin/sleep", "20"], limit));
        assert!(quiet_for(&["/bin/true"], Duration::from_secs(20)));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
