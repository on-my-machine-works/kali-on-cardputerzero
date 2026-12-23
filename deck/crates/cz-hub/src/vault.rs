use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const IMAGE: &str = "/var/lib/cz-vault/vault.img";
const CONTAINER_CONF: &str = "/var/lib/cz-vault/container.conf";
pub const WIPE_PIN: &str = "/var/lib/cz-vault/wipe-pin.json";
const MAPPER: &str = "/dev/mapper/cz_vault";

pub const LOCKED: &str = "Unlock Storage Vault first";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    Locked,
    Open,
}

pub fn state() -> State {
    state_from(
        Path::new(IMAGE),
        Path::new(CONTAINER_CONF),
        Path::new(WIPE_PIN),
        Path::new(MAPPER),
    )
}

pub fn external_container() -> Option<PathBuf> {
    configured_container_in(Path::new(CONTAINER_CONF), Path::new(IMAGE))
}

fn configured_container_in(conf: &Path, default_image: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(conf).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let val = trimmed
            .strip_prefix("CONTAINER=")
            .unwrap_or(trimmed)
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        if val.starts_with('/') {
            let path = PathBuf::from(val);
            if path != default_image {
                return Some(path);
            }
        }
        break;
    }
    None
}

fn state_from(image: &Path, conf: &Path, wipe_pin: &Path, mapper: &Path) -> State {
    if configured_container_in(conf, image).is_some() {
        return if mapper.exists() { State::Open } else { State::Locked };
    }
    let base = state_of(image, mapper);
    if base == State::Off && wipe_pin.try_exists().unwrap_or(false) {
        State::Locked
    } else {
        base
    }
}

fn state_of(image: &Path, mapper: &Path) -> State {
    match (image.try_exists().unwrap_or(true), mapper.exists()) {
        (false, _) => State::Off,
        (true, false) => State::Locked,
        (true, true) => State::Open,
    }
}

pub fn check() -> io::Result<()> {
    if state() == State::Off {
        return Ok(());
    }
    let mounted = std::fs::metadata(MAPPER).and_then(|mapper| {
        std::fs::symlink_metadata("/home/kali/captures")
            .map(|dir| dir.is_dir() && dir.dev() == mapper.rdev())
    });
    if !mounted.unwrap_or(false) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, LOCKED));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_and_its_mapping_give_the_state() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let gone = here.join("no-such-file");
        assert_eq!(state_of(&gone, &gone), State::Off);
        assert_eq!(
            state_of(&gone, here),
            State::Off,
            "left by a reset that was cut short"
        );
        assert_eq!(state_of(here, &gone), State::Locked);
        assert_eq!(state_of(here, here), State::Open);
    }

    #[test]
    fn external_container_override_and_wipe_pin_report_locked_until_mapped() {
        let tmp = std::env::temp_dir().join(format!("cz-hub-vault-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let gone = tmp.join("missing.img");
        let conf = tmp.join("container.conf");
        let wipe = tmp.join("wipe-pin.json");
        let mapped = tmp.join("mapped");
        std::fs::write(&mapped, b"").unwrap();

        assert_eq!(state_from(&gone, &conf, &wipe, &gone), State::Off);

        std::fs::write(&conf, "CONTAINER=/media/kali/USB/vault.img\n").unwrap();
        assert_eq!(state_from(&gone, &conf, &wipe, &gone), State::Locked);
        assert_eq!(state_from(&gone, &conf, &wipe, &mapped), State::Open);

        std::fs::remove_file(&conf).unwrap();
        std::fs::write(&wipe, b"{}\n").unwrap();
        assert_eq!(state_from(&gone, &conf, &wipe, &gone), State::Locked);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
