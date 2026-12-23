//! Runs a command in cz-term without an LCD, for programs that test their terminal:
//!
//! ```text
//! cargo run -p cz-term --example headless --features test-queries -- 80x24 60 CMD ARGS...
//! ```
//!
//! The first two arguments are the grid and a time limit in seconds. The exit status is the
//! command's, or 124 when the time is up. The terminal answers DECRQCRA here, which no
//! release build does.

include!("../tests/support/crate_root.rs");
#[path = "../tests/support/pty.rs"]
mod pty;

use std::process::{Command, ExitCode};
use std::time::Duration;

const USAGE: &str = "usage: headless COLSxROWS SECONDS CMD [ARGS...]";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let size = args.first().and_then(|a| {
        let (cols, rows) = a.to_str()?.split_once('x')?;
        Some((cols.parse().ok()?, rows.parse().ok()?))
    });
    let secs = args.get(1).and_then(|a| a.to_str()?.parse().ok());
    let (Some((cols, rows)), Some(secs), Some(program)) = (size, secs, args.get(2)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let mut cmd = Command::new(program);
    cmd.args(&args[3..]);
    let status = pty::Session::start(cols, rows, cmd)
        .and_then(|mut session| session.run(Duration::from_secs(secs)));
    match status {
        Ok(Some(status)) => ExitCode::from(status.code().unwrap_or(128) as u8),
        Ok(None) => ExitCode::from(124),
        Err(e) => {
            eprintln!("headless: {}: {e}", program.to_string_lossy());
            ExitCode::from(127)
        }
    }
}
