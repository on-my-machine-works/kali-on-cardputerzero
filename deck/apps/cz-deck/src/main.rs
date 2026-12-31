use std::path::Path;

fn dispatch(tag: &str, rest: &[String]) -> Option<Result<(), slint::PlatformError>> {
    match tag.trim_start_matches('-') {
        "lookglass" | "cz-lookglass" => Some(cz_lookglass::run(rest.first().cloned())),
        "jack" | "cz-jack" => Some(cz_jack::run()),
        "netmap" | "cz-netmap" => Some(cz_netmap::run()),
        "pktlens" | "cz-pktlens" => Some(cz_pktlens::run()),
        "spiflash" | "cz-spiflash" => Some(cz_spiflash::run()),
        "camera" | "cz-camera" => Some(cz_camera::run()),
        "wardrive" | "cz-wardrive" => {
            if let Some(code) = cz_wardrive::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_wardrive::run())
        }
        "timesync" | "cz-timesync-ui" => {
            let headless = rest.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-h" | "--help"
                        | "--status"
                        | "--once"
                        | "--dry-run"
                        | "--json"
                        | "--apply-utc"
                        | "--timeout"
                        | "--wait"
                        | "--host"
                        | "--no-rail"
                )
            });
            if headless {
                let exe = std::env::current_exe()
                    .ok()
                    .map(|p| p.with_file_name("cz-timesync"))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| Path::new("/usr/bin/cz-timesync").to_path_buf());
                match std::process::Command::new(&exe).args(rest).status() {
                    Ok(st) => std::process::exit(st.code().unwrap_or(1)),
                    Err(e) => {
                        eprintln!("cz-deck: failed to run {}: {e}", exe.display());
                        std::process::exit(1);
                    }
                }
            }
            Some(cz_timesync_ui::run())
        }
        "nfc" | "cz-nfc" => {
            if let Some(code) = cz_nfc::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_nfc::run())
        }
        "subghz" | "cz-subghz" => {
            if let Some(code) = cz_subghz::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_subghz::run())
        }
        "loramon" | "cz-loramon" => {
            if let Some(code) = cz_loramon::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_loramon::run())
        }
        "mesh" | "cz-mesh" => {
            if let Some(code) = cz_mesh::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_mesh::run())
        }
        "probe" | "cz-probe" => {
            if let Some(code) = cz_probe::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_probe::run())
        }
        "radio" | "cz-radio" => {
            if let Some(code) = cz_radio::cli(rest) {
                std::process::exit(code);
            }
            Some(cz_radio::run())
        }
        "usb-deck" | "kali-usb-deck" => {
            if let Some(code) = kali_usb_deck::cli(rest) {
                std::process::exit(code);
            }
            Some(kali_usb_deck::run(rest))
        }
        "camera-player" => {
            cz_camera::jack::player();
            Some(Ok(()))
        }
        _ => None,
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let all: Vec<String> = std::env::args().collect();
    let argv0 = all.first().map(String::as_str).unwrap_or_default();
    let usage = "Usage: cz-deck <--lookglass|--jack|--netmap|--pktlens|--spiflash|--camera|--wardrive|--timesync|--nfc|--subghz|--loramon|--mesh|--probe|--radio|--usb-deck> [args...]";
    if let Some(stem) = Path::new(argv0).file_name().and_then(|s| s.to_str()) {
        if stem != "cz-deck" {
            if let Some(res) = dispatch(stem, &all[1..]) {
                return res;
            }
        }
    }
    if let Some(first) = all.get(1) {
        if first == "-h" || first == "--help" {
            eprintln!("{usage}");
            return Ok(());
        }
        if let Some(res) = dispatch(first, &all[2..]) {
            return res;
        }
    }
    eprintln!("{usage}");
    std::process::exit(2);
}
