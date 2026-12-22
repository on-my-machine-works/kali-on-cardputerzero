//! Modes that live in other apps now. Their flags still work: this process becomes the
//! app that took the mode over.

use std::os::unix::process::CommandExt;
use std::process::Command;

/// An old flag, the program that took it over, and what to run it with.
type Moved = (&'static str, &'static str, &'static [&'static str]);

const MOVED: [Moved; 4] = [
    ("--lan-scan", "cz-deck", &["--netmap"]),
    ("--pkt-sniff", "cz-deck", &["--pktlens"]),
    ("--wifi-recon", "cz-deck", &["--wardrive"]),
    // `czctl` alone only prints its usage. USB Arsenal has the actions this mode had:
    // USB network, Combo and the host proxy.
    ("--net-matrix", "czctl", &["open", "usb-arsenal"]),
];

/// The program and arguments `args` (without the program name) now stand for, with
/// what else was given passed on.
fn target(args: &[String]) -> Option<(&'static str, Vec<String>)> {
    let (flag, program, now) = MOVED.iter().find(|(flag, ..)| args.iter().any(|a| a == flag))?;
    let rest = args.iter().filter(|a| a != flag).cloned();
    Some((program, now.iter().map(|a| a.to_string()).chain(rest).collect()))
}

/// Become the app a moved mode is in. Returns when `args` name no moved mode, and with
/// the reason when the app could not be run.
pub fn exec_moved(args: &[String]) -> Result<(), String> {
    let Some((program, args)) = target(args) else { return Ok(()) };
    let path = flipctl_app::xdg::cz_bin_str(program);
    let why = Command::new(&path).args(args).exec();
    Err(format!("{path}: {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(args: &[&str]) -> Option<(&'static str, String)> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        target(&args).map(|(program, args)| (program, args.join(" ")))
    }

    #[test]
    fn moved_modes_name_the_app_that_has_them() {
        assert_eq!(of(&["--lan-scan"]), Some(("cz-deck", "--netmap".into())));
        assert_eq!(of(&["--pkt-sniff"]), Some(("cz-deck", "--pktlens".into())));
        assert_eq!(of(&["--wifi-recon", "--mock"]), Some(("cz-deck", "--wardrive --mock".into())));
        assert_eq!(of(&["--net-matrix"]), Some(("czctl", "open usb-arsenal".into())));
        for kept in [&["--sysmon"][..], &["--bt-deck"], &["--bt-hid"], &["--ir-deck"], &[]] {
            assert_eq!(of(kept), None);
        }
    }
}
