//! One program for the system tools, which are links to it. It takes the tool from the name that
//! starts it, or from the first argument of `cz-sys`. No other name starts a tool.

mod backlight;

use std::env::ArgsOs;
use std::path::Path;
use std::process::ExitCode;

use cz_os::out;

const USAGE: &str = "\
Usage: cz-sys TOOL ...    The same as cz-TOOL ...
TOOL: backlight-off-level, boot-config, ota, share, stealth, tunnel, usb-gadget, vault";
const WRONG_USAGE: u8 = 2;

type Tool = fn(ArgsOs) -> ExitCode;

fn tool(name: &str) -> Option<Tool> {
    Some(match name {
        "backlight-off-level" => backlight::run,
        "boot-config" => |args| cz_boot_config::run(args),
        "ota" => |args| cz_ota::run(args),
        "share" => |args| cz_share::run(args),
        "stealth" => |args| cz_stealth::run(args),
        "tunnel" => |args| cz_tunnel::run(args),
        // The panel uses the first name.
        "flipper-gadget" | "usb-gadget" => |args| cz_gadget::run(args),
        "vault" => |args| cz_vault::run(args),
        _ => return None,
    })
}

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let started_as = args.next().unwrap_or_default();
    let name = Path::new(&started_as).file_name().unwrap_or_default();
    let word = name.to_str().and_then(|name| name.strip_prefix("cz-"));
    if word == Some("sys") {
        return by_argument(args);
    }
    match word.and_then(tool) {
        Some(run) => run(args),
        None => {
            out::error(format!("cz-sys: unknown program name {name:?}"));
            WRONG_USAGE.into()
        }
    }
}

fn by_argument(mut args: ArgsOs) -> ExitCode {
    let name = args.next().unwrap_or_default();
    let name = name.to_str().unwrap_or_default();
    if let Some(run) = tool(name) {
        return run(args);
    }
    if matches!(name, "-h" | "--help") {
        out::line(USAGE);
        return ExitCode::SUCCESS;
    }
    out::error(USAGE);
    WRONG_USAGE.into()
}
