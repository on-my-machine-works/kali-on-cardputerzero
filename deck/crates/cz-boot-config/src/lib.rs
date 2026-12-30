//! `cz-boot-config`: edits the CZ-MANAGED block of a Raspberry Pi `config.txt`. Lines outside the
//! block belong to the user.
//!
//! The firmware uses the last value of a key, and a `[section]` line filters every line below it,
//! up to the next one. So the block must not end up under somebody's `[cm5]`.

mod config;
mod text;

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::ExitCode;

use cz_os::{files, out};

use config::Config;
use text::{Line, Text};

const USAGE: &str = "\
cz-boot-config - Edit the CZ-MANAGED block of a Raspberry Pi config.txt.

Used by cz-board and cz-cap-uart. Lines outside the block belong to the user.

  cz-boot-config FILE check                Succeeds if the block is whole and takes effect
  cz-boot-config FILE uart-get             Print the UART setting the firmware uses: on | off
  cz-boot-config FILE uart on|off          Set the UART
  cz-boot-config FILE uart-sync on|off     Keep the UART as config.txt has it, else use this value;
                                           print the result
  cz-boot-config FILE board \"OVERLAY...\"   Set the V0.3 overlays; \"\" removes them
  cz-boot-config --resolve [ROOT]          Validate and print the Kali boot layout
";
const WRONG_USAGE: u8 = 2;
const NO_BASE_OVERLAY: u8 = 3;

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    if args.first().and_then(|a| a.to_str()) == Some("--resolve") {
        if args.len() > 2 {
            return usage();
        }
        let root = args.get(1).map_or(Path::new("/"), Path::new);
        return match cz_os::boot::resolve(root) {
            Ok(layout) => {
                out::line(format!("mode\t{}", layout.mode.as_str()));
                out::line(format!("active_os\t{}", layout.active_os.as_str()));
                out::line(format!("boot_dir\t{}", layout.boot_dir.display()));
                out::line(format!(
                    "primary_config\t{}",
                    layout.primary_config.display()
                ));
                out::line(format!("cmdline\t{}", layout.cmdline.display()));
                out::line(format!("overlays_dir\t{}", layout.overlays_dir.display()));
                for cfg in &layout.sync_configs {
                    out::line(format!("sync_config\t{}", cfg.display()));
                }
                ExitCode::SUCCESS
            }
            Err(why) => {
                out::error(format!("cz-boot-config: {why}"));
                ExitCode::FAILURE
            }
        };
    }
    let Some((path, words)) = args.split_first() else {
        return usage();
    };
    let words: Vec<_> = words.iter().map(|word| word.to_string_lossy()).collect();
    let words: Vec<_> = words.iter().map(|word| word.as_ref()).collect();
    match edit(Path::new(path), &words) {
        Ok(code) => code,
        Err(e) => {
            let why = cz_os::plain(&e);
            out::error(format!("cz-boot-config: {}: {why}", path.display()));
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    out::error(USAGE.trim_end());
    WRONG_USAGE.into()
}

fn edit(path: &Path, words: &[&str]) -> io::Result<ExitCode> {
    let is_on = |mode: &str| mode == "on";
    let (["check" | "uart-get", ..] | ["uart" | "uart-sync", "on" | "off", ..] | ["board", _]) =
        words
    else {
        return Ok(usage());
    };
    let old = fs::read(path)?;
    let text = Text::parse(&old);
    let mut config = Config::parse(&text.lines);
    match words {
        ["check", ..] if config.is_in_order() => return Ok(ExitCode::SUCCESS),
        ["check", ..] => return Ok(ExitCode::FAILURE),
        ["uart-get", ..] => {
            let all = config::with_filter(&text.lines, config::ALL);
            out::line(on_off(config::uart_of(all).unwrap_or(false)));
            return Ok(ExitCode::SUCCESS);
        }
        ["uart-sync", mode, ..] => {
            let now = config.user_uart().or(config.uart);
            let on = now.unwrap_or(is_on(mode));
            out::line(on_off(on));
            config.set_uart(on);
        }
        ["uart", mode, ..] => {
            config.drop_user_uart();
            config.set_uart(is_on(mode));
        }
        [_, overlays, ..] => {
            if !config.set_board(overlays) {
                return Ok(NO_BASE_OVERLAY.into());
            }
        }
        _ => {}
    }
    save(path, &old, &text.render(&config.render()))?;
    Ok(ExitCode::SUCCESS)
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// A power cut leaves the old or the new file, also on the FAT partition of the firmware.
fn save(path: &Path, old: &[u8], new: &[u8]) -> io::Result<()> {
    if old == new {
        return Ok(());
    }
    files::replace(path, new, |file| {
        // FAT has no modes. The mount decides them, and a change can be refused.
        let _ = file.set_permissions(Permissions::from_mode(0o644));
        Ok(())
    })?;
    let folder = path.parent().filter(|folder| *folder != Path::new(""));
    files::sync_dir(folder.unwrap_or(Path::new(".")));
    Ok(())
}
