//! `cz-usb-gadget`: what a computer sees on the USB-C port. A network port at 10.55.0.1, a
//! keyboard, a drive, or the files in `~/Public` over MTP.

mod drive;
mod gadget;
mod mtp;
mod net;

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

use cz_os::run::{as_root, output};
use cz_os::users::{self, User};
use cz_os::{files, out};

use drive::Drive;
use gadget::Function;

/// `sudo` has rules for this path.
const PROGRAM: &str = "/usr/bin/cz-usb-gadget";
const USAGE: &str = "Usage: cz-usb-gadget {status|net|router-lan|hid|combo|mtp|iso <file>|\
                     loot <file>|create-loot [mb]|off}";
const OWNER: &str = "kali";

/// The error is the whole message.
type Result<T = ()> = std::result::Result<T, String>;

fn on(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |e| format!("ERROR: {}: {}", path.display(), cz_os::plain(&e))
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    let device = Device::from_env();
    let command = args
        .first()
        .map_or("status".into(), |arg| arg.to_string_lossy());
    let done = match &*command {
        "status" => {
            device.show();
            return ExitCode::SUCCESS;
        }
        "net" | "router-lan" | "hid" | "combo" | "mtp" | "iso" | "loot" | "create-loot" | "off" => {
            if device.is_real && users::euid() != 0 {
                return as_root(PROGRAM, &args);
            }
            device.change(&command, &args[1..])
        }
        _ => Err(USAGE.into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            out::error(why);
            ExitCode::FAILURE
        }
    }
}

struct Device {
    root: PathBuf,
    is_real: bool,
}

impl Device {
    fn from_env() -> Device {
        // A folder that stands in for / in the tests. `sudo` does not pass it on.
        let root = std::env::var_os("CZ_GADGET_ROOT").filter(|root| !root.is_empty());
        Device {
            is_real: root.as_ref().is_none_or(|root| root == "/"),
            root: root.unwrap_or("/".into()).into(),
        }
    }

    fn path(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    fn wait(&self, ms: u64) {
        sleep(Duration::from_millis(if self.is_real {
            ms
        } else {
            ms / 50
        }));
    }

    fn user(&self, name: &str) -> Result<User> {
        let user = users::user_in(&self.path("etc/passwd"), name);
        user.ok_or_else(|| format!("ERROR: there is no user {name}"))
    }

    /// The user that asked through `sudo`. `None` when root itself did.
    fn asking_user(&self) -> Option<String> {
        let user = std::env::var("SUDO_USER").ok()?;
        (!user.is_empty() && user != "root").then_some(user)
    }

    /// The kernel can say no to a value, and then this says why.
    fn write(&self, path: &Path, value: &str) -> Result {
        fs::write(path, format!("{value}\n")).map_err(on(path))
    }

    fn change(&self, command: &str, args: &[OsString]) -> Result {
        match command {
            "net" => {
                self.stop();
                self.start_net()
            }
            "router-lan" => {
                self.stop();
                self.start("CardputerZero Kali Router LAN", "0x0104", &[Function::Net])?;
                self.net_up(false)
            }
            "hid" => {
                self.stop();
                self.start("CardputerZero Kali HID", "0x0105", &[Function::Keyboard])?;
                out::line("HID keyboard gadget active at /dev/hidg0");
                Ok(())
            }
            "combo" => {
                self.stop();
                let functions = [Function::Net, Function::Keyboard];
                self.start("CardputerZero Kali Net+HID", "0x0106", &functions)?;
                self.net_up(true)?;
                out::line("Composite USB Net + HID gadget active (/dev/hidg0 + usb0)");
                Ok(())
            }
            "mtp" => self.start_mtp(),
            "iso" | "loot" => {
                let is_loot = command == "loot";
                let Some(path) = args.first() else {
                    let file = if is_loot {
                        "<path-to-loot.img>"
                    } else {
                        "<path-to.iso|.img>"
                    };
                    return Err(format!("Usage: cz-usb-gadget {command} {file}"));
                };
                // The gadget in use stays when this image is refused.
                let drive = Drive::open(self, Path::new(path), is_loot)?;
                let shown = Path::new(path).display();
                self.stop();
                let (product, id, what) = if is_loot {
                    (
                        "CardputerZero Kali Loot Drive",
                        "0x0109",
                        "Read-write Loot IMG",
                    )
                } else {
                    (
                        "CardputerZero Kali Boot Drive",
                        "0x0108",
                        "Read-only Bootable ISO/IMG",
                    )
                };
                // The keyboard is there from the start, so that a payload does not need another
                // mode, which would take the drive away from the computer.
                let functions = [Function::Net, Function::Drive(&drive), Function::Keyboard];
                self.start(product, id, &functions)?;
                self.net_up(true)?;
                out::line(format!("{what} gadget active: {shown}"));
                Ok(())
            }
            "create-loot" => self.create_loot(args),
            _ => {
                self.stop();
                self.set_power("1-1", "auto");
                out::line("USB gadget disabled.");
                Ok(())
            }
        }
    }

    fn start_net(&self) -> Result {
        self.start("CardputerZero Kali Flipper Net", "0x0104", &[Function::Net])?;
        self.net_up(true)
    }

    fn show(&self) {
        let read = |path: &Path| files::text(path).trim_end().to_string();
        out::line(format!(
            "UDC controller : {}",
            self.controller().unwrap_or("none".into())
        ));
        let mux = read(&self.path("sys/class/leds/ext_usb_gpio_fun/brightness"));
        if !mux.is_empty() {
            out::line(format!("Header USB mux : {mux} (0=GPIO23/26, 1=USB hub)"));
        }
        let gadget = self.gadget();
        if gadget.is_dir() {
            out::line(format!(
                "USB gadget     : ACTIVE (UDC={})",
                read(&gadget.join("UDC"))
            ));
            for function in self.functions() {
                out::line(format!("  function: {function}"));
            }
            let lun = gadget.join("functions/mass_storage.0/lun.0");
            let backing = read(&lun.join("file"));
            if !backing.is_empty() {
                out::line(format!(
                    "  backing : {backing} (ro={})",
                    read(&lun.join("ro"))
                ));
            }
        } else {
            out::line("USB gadget     : INACTIVE");
        }
        out::raw(&output(&["ip", "-4", "-br", "addr", "show", "usb0"]).unwrap_or_default());
    }
}
