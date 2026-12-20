use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const IMAGE: &str = "/var/lib/cz-vault/vault.img";
const MAPPER: &str = "/dev/mapper/cz_vault";

pub const LOCKED: &str = "Unlock Storage Vault first";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    Locked,
    Open,
}

pub fn state() -> State {
    state_of(Path::new(IMAGE), Path::new(MAPPER))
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
}
