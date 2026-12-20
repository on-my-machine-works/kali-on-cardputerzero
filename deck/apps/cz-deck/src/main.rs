use std::path::Path;

fn dispatch(tag: &str) -> Option<Result<(), slint::PlatformError>> {
    match tag.trim_start_matches('-') {
        "lookglass" | "cz-lookglass" => Some(cz_lookglass::run()),
        "jack" | "cz-jack" => Some(cz_jack::run()),
        "netmap" | "cz-netmap" => Some(cz_netmap::run()),
        "pktlens" | "cz-pktlens" => Some(cz_pktlens::run()),
        "spiflash" | "cz-spiflash" => Some(cz_spiflash::run()),
        "camera" | "cz-camera" => Some(cz_camera::run()),
        "camera-player" => {
            cz_camera::jack::player();
            Some(Ok(()))
        }
        _ => None,
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_default();
    if let Some(first) = args.next() {
        if first == "-h" || first == "--help" {
            eprintln!("Usage: cz-deck <--lookglass|--jack|--netmap|--pktlens|--spiflash|--camera>");
            return Ok(());
        }
        if let Some(res) = dispatch(&first) {
            return res;
        }
    }
    if let Some(stem) = Path::new(&argv0).file_name().and_then(|s| s.to_str()) {
        if let Some(res) = dispatch(stem) {
            return res;
        }
    }
    eprintln!("Usage: cz-deck <--lookglass|--jack|--netmap|--pktlens|--spiflash|--camera>");
    std::process::exit(2);
}
