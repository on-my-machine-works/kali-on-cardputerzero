//! The command line. An error never repeats what was typed, because it can hold a password.

use super::error::{told, Result};
use super::switches::{ENGINES, KILLSWITCH, SCENES, SCOPES, STORAGE, TOGGLE, USB_FLIP};

const WRONG_USAGE: u8 = 2;

const USAGE: &str = "\
cz-tunnel - Scenes for proxies, tunnels and VPNs, with a kill switch.

Usage:
  sudo cz-tunnel up --scene <scene> [options]     Start a scene
  sudo cz-tunnel down [--keep-killswitch]         Stop the scene and undo its changes
  cz-tunnel status [--json | --badge]             Show the scene and its switches
  sudo cz-tunnel verify [--json]                  Check the exit IP, the latency and DNS leaks
  sudo cz-tunnel import --from <source> [options] Save a profile
  sudo cz-tunnel list-profiles [--json]           List the profiles
  sudo cz-tunnel portal-grace [--seconds N]       Open the kill switch to log in to a Wi-Fi portal

Run cz-tunnel <command> --help for the options of a command.
Exit codes: 0 done, 1 refused, 2 failed or wrong usage, 3 program not installed, 4 cancelled.
";

const UP: &str = "\
Usage: sudo cz-tunnel up --scene <scene> [options]

Each scene has its own preset. The other options change one switch of it.

  --scene            sidekick, shield, travel-router, dropbox, surgical, iot-tap
  --profile          Name of a saved profile, or an address
  --upstream         Address of the server, such as socks5h://10.55.0.2:1080
  --import           host-auto: look for a proxy on the USB host (sidekick)
  --scope            env-only, local-socks, global-tun, gateway-share, reverse-pivot, ingress-tap
  --engine           none, hev, wg, ssh, redsocks, sing-box, ligolo, tailscale, tor
  --dns              untouched, tunnel-strict, portal-grace[=<5..3600 seconds>]
  --killswitch       off, strict
  --lan-bypass       on, off: reach the local network outside the tunnel
  --stealth-couple   on, off: refuse incoming connections on physical interfaces
  --storage          ephemeral, persistent
  --on-usb-flip      auto-teardown, pause-wait, ignore
  --share-mode       hotspot, lan, to-lan: how travel-router starts Net Sharing
  --ca-cert          CA certificate to offer at http://10.66.0.1:8088/ca.crt (iot-tap)
  --ssh-key          Private key file (engine ssh)
  --ssh-known-hosts  File with the host keys to accept, and no others (engine ssh)
";

const DOWN: &str = "\
Usage: sudo cz-tunnel down [--keep-killswitch]

  --keep-killswitch  Stop the tunnel, but keep blocking traffic outside it (badge KILL)
";

const STATUS: &str = "\
Usage: cz-tunnel status [--json | --badge]

  --json   Print the whole state
  --badge  Print only the badge of the status bar
";

const VERIFY: &str = "\
Usage: sudo cz-tunnel verify [--json]

  --json   Print the report as JSON
";

const IMPORT: &str = "\
Usage: sudo cz-tunnel import --from <source> [<address or file>] [options]

  --from     qr, uri, file, stdin, host-auto
  --uri      The address, when it comes from uri. Without one, it is read from stdin
  --file     The file, when it comes from file
  --name     Name of the profile. Without one, it comes from the server
  --storage  ephemeral (default, in RAM), persistent
  --json     Print the result as JSON
";

const PORTAL_GRACE: &str = "\
Usage: sudo cz-tunnel portal-grace [--seconds N]

  --seconds  5 to 3600 (default 120). It ends sooner when the Internet can be reached
";

const LIST_PROFILES: &str = "\
Usage: sudo cz-tunnel list-profiles [--json]

  --json   Print the list as JSON
";

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Help(&'static str),
    Up(Box<Up>),
    Down { keep_killswitch: bool },
    Status(Show),
    Verify { json: bool },
    Import(Box<Import>),
    PortalGrace { seconds: i64 },
    ListProfiles { json: bool },
    // The commands below are for udev, NetworkManager, systemd and `cz-tunnel` itself.
    UsbEvent { action: String, device: String },
    PortalGraceWatch,
    ServeCaHttp,
    RefreshShare,
    ReassertDns,
    Reconcile { nonblock: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    Text,
    Json,
    Badge,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Up {
    pub scene: Option<String>,
    pub profile: Option<String>,
    pub upstream: Option<String>,
    pub from_host: bool,
    /// The switches that were given, by their keys in `Switches`.
    pub switches: Vec<(&'static str, String)>,
    pub share_mode: Option<String>,
    pub ca_cert: Option<String>,
    pub ssh_key: Option<String>,
    pub ssh_known_hosts: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Import {
    pub from: String,
    pub target: Option<String>,
    pub name: Option<String>,
    pub persistent: bool,
    pub json: bool,
}

fn wrong<T>(why: impl std::fmt::Display) -> Result<T> {
    Err(told(format!("{why}. Run cz-tunnel --help"), WRONG_USAGE))
}

/// An option with its value and the values that it can have. An empty list allows all.
type Choice = (&'static str, &'static [&'static str]);

#[rustfmt::skip]
const UP_OPTIONS: [Choice; 16] = [
    ("scene", &SCENES),
    ("scope", &SCOPES),
    ("engine", &ENGINES),
    ("dns", &[]),
    ("killswitch", &KILLSWITCH),
    ("lan-bypass", &TOGGLE),
    ("stealth-couple", &TOGGLE),
    ("storage", &STORAGE),
    ("on-usb-flip", &USB_FLIP),
    ("profile", &[]),
    ("upstream", &[]),
    ("import", &["host-auto"]),
    ("share-mode", &["hotspot", "lan", "to-lan"]),
    ("ca-cert", &[]),
    ("ssh-key", &[]),
    ("ssh-known-hosts", &[]),
];
const IMPORT_OPTIONS: [Choice; 5] = [
    ("from", &["qr", "uri", "file", "host-auto", "stdin"]),
    ("uri", &[]),
    ("file", &[]),
    ("name", &[]),
    ("storage", &STORAGE),
];

#[derive(Default)]
struct Given {
    values: Vec<(&'static str, String)>,
    flags: Vec<&'static str>,
    words: Vec<String>,
    help: bool,
}

impl Given {
    fn read(
        args: impl Iterator<Item = String>,
        options: &[Choice],
        flags: &[&'static str],
        most_words: usize,
    ) -> Result<Given> {
        let mut given = Given::default();
        let mut args = args.peekable();
        let mut only_words = false;
        while let Some(arg) = args.next() {
            if only_words || arg == "-" || !arg.starts_with('-') {
                if given.words.len() == most_words {
                    return wrong("Unexpected argument");
                }
                given.words.push(arg);
                continue;
            }
            if arg == "--" {
                only_words = true;
                continue;
            }
            if arg == "--help" || arg == "-h" {
                given.help = true;
                return Ok(given);
            }
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (arg.as_str(), None),
            };
            let name = name.strip_prefix("--").unwrap_or_default();
            if let Some(flag) = flags.iter().find(|flag| **flag == name) {
                if value.is_some() {
                    return wrong(format!("--{flag} takes no value"));
                }
                given.flags.push(flag);
                continue;
            }
            let Some((name, allowed)) = options.iter().find(|(option, _)| *option == name) else {
                return wrong("Unknown option");
            };
            let next = || args.next_if(|next| !next.starts_with('-') || is_value_with_a_dash(next));
            let Some(value) = value.or_else(next) else {
                return wrong(format!("--{name} needs a value"));
            };
            if !allowed.is_empty() && !allowed.contains(&value.as_str()) {
                return wrong(format!("--{name} must be one of {}", allowed.join(", ")));
            }
            given.values.push((name, value));
        }
        Ok(given)
    }

    /// The last one counts. An empty value is as if it was not given.
    fn take(&self, name: &str) -> Option<String> {
        let last = self.values.iter().rev().find(|(n, _)| *n == name);
        last.map(|(_, value)| value.clone())
            .filter(|value| !value.is_empty())
    }

    fn has(&self, flag: &str) -> bool {
        self.flags.contains(&flag)
    }
}

/// `-` for stdin, or a negative number.
fn is_value_with_a_dash(text: &str) -> bool {
    text == "-" || text.parse::<f64>().is_ok()
}

const SWITCH_OPTIONS: [(&str, &str); 8] = [
    ("scope", "scope"),
    ("engine", "engine"),
    ("dns", "dns"),
    ("killswitch", "killswitch"),
    ("lan-bypass", "lan_bypass"),
    ("stealth-couple", "stealth_couple"),
    ("storage", "storage"),
    ("on-usb-flip", "on_usb_flip"),
];

pub fn parse(args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<Command> {
    let args: Result<Vec<String>, _> = args.into_iter().map(|arg| arg.into_string()).collect();
    let Ok(args) = args else {
        return wrong("An argument is not UTF-8 text");
    };
    let mut args = args.into_iter();
    let Some(command) = args.next() else {
        return wrong("No command given");
    };
    let mut help = "";
    let mut read =
        |usage, options: &[Choice], flags: &[&'static str], most_words| -> Result<Given> {
            help = usage;
            Given::read(args.by_ref(), options, flags, most_words)
        };
    let (given, command): (Given, fn(&Given) -> Result<Command>) = match command.as_str() {
        "--help" | "-h" => return Ok(Command::Help(USAGE)),
        "up" => (read(UP, &UP_OPTIONS, &[], 0)?, |given| {
            let switches = SWITCH_OPTIONS.iter();
            Ok(Command::Up(Box::new(Up {
                scene: given.take("scene"),
                profile: given.take("profile"),
                upstream: given.take("upstream"),
                from_host: given.take("import").is_some(),
                switches: switches
                    .filter_map(|(name, key)| Some((*key, given.take(name)?)))
                    .collect(),
                share_mode: given.take("share-mode"),
                ca_cert: given.take("ca-cert"),
                ssh_key: given.take("ssh-key"),
                ssh_known_hosts: given.take("ssh-known-hosts"),
            })))
        }),
        "down" => (read(DOWN, &[], &["keep-killswitch"], 0)?, |given| {
            Ok(Command::Down {
                keep_killswitch: given.has("keep-killswitch"),
            })
        }),
        "status" => (read(STATUS, &[], &["json", "badge"], 0)?, |given| {
            match (given.has("json"), given.has("badge")) {
                (true, true) => wrong("Use --json or --badge, not both"),
                (true, _) => Ok(Command::Status(Show::Json)),
                (_, true) => Ok(Command::Status(Show::Badge)),
                _ => Ok(Command::Status(Show::Text)),
            }
        }),
        "verify" => (read(VERIFY, &[], &["json"], 0)?, |given| {
            Ok(Command::Verify {
                json: given.has("json"),
            })
        }),
        "import" => (read(IMPORT, &IMPORT_OPTIONS, &["json"], 1)?, |given| {
            let Some(from) = given.take("from") else {
                return wrong("import needs --from");
            };
            let word = given.words.first().cloned().filter(|word| !word.is_empty());
            let option = if from == "uri" || from == "file" {
                given.take(&from)
            } else {
                None
            };
            Ok(Command::Import(Box::new(Import {
                target: word.or(option),
                from,
                name: given.take("name"),
                persistent: given.take("storage").as_deref() == Some("persistent"),
                json: given.has("json"),
            })))
        }),
        "portal-grace" => (read(PORTAL_GRACE, &[("seconds", &[])], &[], 0)?, |given| {
            let seconds = given.take("seconds").unwrap_or_else(|| "120".into());
            match seconds.parse() {
                Ok(seconds) => Ok(Command::PortalGrace { seconds }),
                Err(_) => wrong("--seconds must be a whole number"),
            }
        }),
        "list-profiles" => (read(LIST_PROFILES, &[], &["json"], 0)?, |given| {
            Ok(Command::ListProfiles {
                json: given.has("json"),
            })
        }),
        "_usb-event" => (read(USAGE, &[], &[], 2)?, |given| {
            match given.words.as_slice() {
                [action, device] => Ok(Command::UsbEvent {
                    action: action.clone(),
                    device: device.clone(),
                }),
                _ => wrong("_usb-event needs an action and a device"),
            }
        }),
        "_portal-grace-watch" => (read(USAGE, &[], &[], 0)?, |_| Ok(Command::PortalGraceWatch)),
        "_serve-ca-http" => (read(USAGE, &[], &[], 0)?, |_| Ok(Command::ServeCaHttp)),
        "_refresh-share" => (read(USAGE, &[], &[], 0)?, |_| Ok(Command::RefreshShare)),
        "_reassert-dns" => (read(USAGE, &[], &[], 0)?, |_| Ok(Command::ReassertDns)),
        "_reconcile" => (read(USAGE, &[], &["nonblock"], 0)?, |given| {
            Ok(Command::Reconcile {
                nonblock: given.has("nonblock"),
            })
        }),
        _ => return wrong("Unknown command"),
    };
    if given.help {
        return Ok(Command::Help(help));
    }
    command(&given)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Result<Command> {
        parse(
            line.split(' ')
                .filter(|word| !word.is_empty())
                .map(Into::into),
        )
    }

    #[test]
    fn options_can_have_a_space_or_an_equals_sign() {
        let want = Up {
            scene: Some("shield".into()),
            upstream: Some("socks5://bob:a=b@h:1".into()),
            switches: vec![
                ("dns", "portal-grace=60".into()),
                ("lan_bypass", "on".into()),
            ],
            ..Up::default()
        };
        for line in [
            "up --scene shield --upstream socks5://bob:a=b@h:1 --dns portal-grace=60 --lan-bypass on",
            "up --scene=sidekick --dns=portal-grace=60 --upstream=socks5://bob:a=b@h:1 --lan-bypass=on --scene=shield",
        ] {
            assert_eq!(read(line).unwrap(), Command::Up(Box::new(want.clone())), "{line}");
        }
    }

    #[test]
    fn commands() {
        assert_eq!(
            read("down --keep-killswitch").unwrap(),
            Command::Down {
                keep_killswitch: true
            }
        );
        assert_eq!(
            read("status --badge").unwrap(),
            Command::Status(Show::Badge)
        );
        assert_eq!(
            read("portal-grace").unwrap(),
            Command::PortalGrace { seconds: 120 }
        );
        assert_eq!(
            read("portal-grace --seconds -5").unwrap(),
            Command::PortalGrace { seconds: -5 }
        );
        assert_eq!(
            read("_reconcile --nonblock").unwrap(),
            Command::Reconcile { nonblock: true }
        );
        let event = Command::UsbEvent {
            action: "add".into(),
            device: "lan0".into(),
        };
        assert_eq!(read("_usb-event add lan0").unwrap(), event);
        for (line, target) in [
            ("import --from uri -", Some("-")),
            ("import --from uri --uri a:1", Some("a:1")),
            ("import a:1 --from uri --uri b:1", Some("a:1")),
            ("import --from file --file /x -- -y", Some("-y")),
            ("import --from uri --file /x", None),
        ] {
            let Command::Import(import) = read(line).unwrap() else {
                panic!("{line}");
            };
            assert_eq!(import.target.as_deref(), target, "{line}");
        }
    }

    #[test]
    fn each_command_has_help() {
        for (command, option) in [
            ("up", "--ssh-known-hosts"),
            ("down", "--keep-killswitch"),
            ("status", "--badge"),
            ("verify", "--json"),
            ("import", "--storage"),
            ("portal-grace", "--seconds"),
            ("list-profiles", "--json"),
        ] {
            let Command::Help(text) = read(&format!("{command} --help")).unwrap() else {
                panic!("{command}");
            };
            assert!(text.contains(option) && text.contains(&format!("cz-tunnel {command}")));
            assert!(USAGE.contains(&format!("cz-tunnel {command} ")));
        }
        let named = |text: &str, option: &str| {
            text.lines()
                .any(|line| line.split_whitespace().next() == Some(&format!("--{option}")))
        };
        assert!(UP_OPTIONS.iter().all(|(option, _)| named(UP, option)));
        assert!(IMPORT_OPTIONS
            .iter()
            .all(|(option, _)| named(IMPORT, option)));
        assert!(read("up --scene x --help").is_err());
        assert_eq!(read("down -h").unwrap(), Command::Help(DOWN));
    }

    #[test]
    fn wrong_usage_does_not_repeat_a_secret() {
        for line in [
            "",
            "SECRET",
            "--SECRET",
            "up SECRET",
            "up --SECRET",
            "up --SECRET=SECRET",
            "up -SECRET",
            "up --sce shield",
            "up --scene SECRET",
            "up --scene",
            "up --upstream --scene shield",
            "up --storage SECRET",
            "down --keep-killswitch=SECRET",
            "status --json --badge",
            "verify SECRET",
            "import",
            "import --from uri a SECRET",
            "import --from SECRET",
            "portal-grace --seconds SECRET",
            "portal-grace --seconds 1.5",
            "_usb-event add",
            "_usb-event add lan0 x",
        ] {
            let error = read(line).unwrap_err();
            assert_eq!(error.code(), WRONG_USAGE, "{line}");
            assert!(!error.to_string().contains("SECRET"), "{line}: {error}");
        }
    }
}
