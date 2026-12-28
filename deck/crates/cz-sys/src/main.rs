//! One program for `cz-vault` and `cz-tunnel`, which are links to it. It takes the tool from the
//! name that starts it, or from the first argument of `cz-sys`. No other name starts a tool.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
Usage: cz-sys vault ...     The same as cz-vault ...
       cz-sys tunnel ...    The same as cz-tunnel ...
";
const WRONG_USAGE: u8 = 2;

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let started_as = args.next().unwrap_or_default();
    let name = Path::new(&started_as).file_name().unwrap_or_default();
    match name.to_str() {
        Some("cz-vault") => cz_vault::run(args),
        Some("cz-tunnel") => cz_tunnel::run(args),
        Some("cz-sys") => by_argument(args),
        _ => {
            let line = format!("cz-sys: unknown program name {name:?}\n");
            let _ = std::io::stderr().write_all(line.as_bytes());
            ExitCode::from(WRONG_USAGE)
        }
    }
}

fn by_argument(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let tool = args.next().unwrap_or_default();
    match tool.to_str() {
        Some("vault") => cz_vault::run(args),
        Some("tunnel") => cz_tunnel::run(args),
        Some("-h" | "--help") => {
            let _ = std::io::stdout().write_all(USAGE.as_bytes());
            ExitCode::SUCCESS
        }
        _ => {
            let _ = std::io::stderr().write_all(USAGE.as_bytes());
            ExitCode::from(WRONG_USAGE)
        }
    }
}
