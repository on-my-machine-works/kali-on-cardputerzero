//! Extra Packages (Settings > Apps & Updates > Extra Packages): software that the system does not
//! need, for users who want it. A set installs with `cz-pkg`, in a terminal,
//! after the user agrees. The menus that need a set offer it too, such as
//! Install Browser in the Web Browser menu, and the shell names the set when one
//! of its commands is missing (`/etc/czctl/shell-integration.sh`).

use std::path::Path;

/// The program that installs Debian packages in a terminal and waits for Enter.
pub const CZ_PKG: &str = "/usr/bin/cz-pkg";

pub struct Package {
    pub name: &'static str,
    /// The Debian packages, which `cz-pkg install` takes.
    pub debs: &'static [&'static str],
    /// Files that are all there when the set is installed.
    pub files: &'static [&'static str],
    /// About how much disk the set and what it needs take.
    pub mb: u32,
}

/// Chawan, the text web browser, in `PACKAGES`.
pub const BROWSER: usize = 0;

/// The rows of the Extra Packages menu, in this order.
pub const PACKAGES: [Package; 13] = [
    Package { name: "Web Browser", debs: &["chawan"], files: &["/usr/bin/cha"], mb: 7 },
    Package { name: "Man Pages", debs: &["man-db"], files: &["/usr/bin/man"], mb: 9 },
    // The size includes the pages that `cz-pkg` downloads after tealdeer.
    Package { name: "tldr Pages", debs: &["tealdeer"], files: &["/usr/bin/tldr"], mb: 35 },
    Package { name: "Git", debs: &["git"], files: &["/usr/bin/git"], mb: 52 },
    Package {
        name: "Build Tools",
        debs: &["build-essential"],
        files: &["/usr/bin/make", "/usr/bin/gcc", "/usr/bin/g++"],
        mb: 240,
    },
    Package {
        name: "Search Tools",
        debs: &["ripgrep", "fd-find", "bat"],
        files: &["/usr/bin/rg", "/usr/bin/fdfind", "/usr/bin/batcat"],
        mb: 14,
    },
    Package {
        name: "Python Dev",
        debs: &["python3-pip", "python3-venv"],
        files: &["/usr/bin/pip3", "/usr/share/doc/python3-venv"],
        mb: 13,
    },
    Package { name: "sing-box", debs: &["sing-box"], files: &["/usr/bin/sing-box"], mb: 28 },
    Package { name: "Ligolo-ng", debs: &["ligolo-ng"], files: &["/usr/bin/ligolo-agent"], mb: 26 },
    Package {
        name: "Tailscale",
        debs: &["tailscale"],
        files: &["/usr/bin/tailscale", "/usr/sbin/tailscaled"],
        mb: 45,
    },
    Package { name: "Tor", debs: &["tor"], files: &["/usr/bin/tor"], mb: 8 },
    // `cz-pkg` runs `cz-cap setup meshtastic` for this one, which also writes the Cap file.
    Package {
        name: "Meshtastic Daemon",
        debs: &["meshtasticd"],
        files: &[
            "/usr/bin/meshtasticd",
            "/etc/meshtasticd/config.d/cardputerzero-cap-lora1262.yaml",
        ],
        mb: 15,
    },
    Package {
        name: "NFC Freefare Tools",
        debs: &["libfreefare-bin"],
        files: &["/usr/bin/mifare-ultralight-info", "/usr/bin/mifare-desfire-info"],
        mb: 2,
    },
];

pub fn installed(i: usize) -> bool {
    PACKAGES[i].files.iter().all(|f| Path::new(f).exists())
}

/// One set's row: installed, or what installing it takes.
pub fn row_status(i: usize) -> String {
    if installed(i) {
        "Installed".into()
    } else {
        format!("Get, {} MB", PACKAGES[i].mb)
    }
}

/// The terminal and arguments that install `debs`, which messages call `name`.
pub fn installer(name: &'static str, debs: &[&'static str]) -> (&'static str, Vec<&'static str>) {
    let mut args = vec![CZ_PKG, "install", name];
    args.extend_from_slice(debs);
    ("/usr/bin/cz-flipper-term", args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installer_names_the_set_then_its_packages() {
        let p = &PACKAGES[5];
        let (prog, args) = installer(p.name, p.debs);
        assert_eq!(prog, "/usr/bin/cz-flipper-term");
        assert_eq!(args, [CZ_PKG, "install", "Search Tools", "ripgrep", "fd-find", "bat"]);
    }

    #[test]
    fn every_set_has_packages_and_files() {
        assert_eq!(PACKAGES[BROWSER].debs, ["chawan"]);
        for p in &PACKAGES {
            assert!(!p.debs.is_empty() && !p.files.is_empty() && p.mb > 0, "{}", p.name);
            assert!(p.files.iter().all(|f| f.starts_with('/')), "{}", p.name);
        }
    }
}
