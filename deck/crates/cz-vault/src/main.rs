use std::process::ExitCode;

fn main() -> ExitCode {
    cz_vault::run(std::env::args_os().skip(1))
}
