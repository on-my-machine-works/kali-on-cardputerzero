//! The settings, the state in `/run`, and the uplink that the user chose.

use std::fs::Permissions;
use std::io::Result;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::SystemTime;

use cz_os::{conf, files, random};

const HEADER: &str =
    "# CardputerZero network sharing (cz-share). Root only: it holds the hotspot password.";
/// Without characters that look alike.
const LETTERS: &[u8; 31] = b"abcdefghjkmnpqrstuvwxyz23456789";
const PSK_LEN: usize = 12;
pub const DIRECT: &str = "direct";

pub fn is_ssid(name: &str) -> bool {
    (1..=32).contains(&name.len()) && !name.contains(['\n', '\r', '"', '\''])
}

pub fn is_psk(psk: &str) -> bool {
    (8..=63).contains(&psk.len()) && !psk.contains(['\n', '\r', '"', '\''])
}

/// `direct`, or the name of a tunnel profile.
pub fn is_uplink(name: &str) -> bool {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes.next().is_some_and(is_word)
        && bytes.all(|b| is_word(b) || b".-".contains(&b))
}

pub fn new_psk() -> Result<String> {
    // The highest numbers would make the first letters more likely.
    let limit = u8::MAX - u8::MAX % LETTERS.len() as u8;
    let mut psk = String::new();
    while psk.len() < PSK_LEN {
        let fair = random::<32>()?.into_iter().filter(|b| *b < limit);
        psk.extend(fair.map(|b| char::from(LETTERS[usize::from(b) % LETTERS.len()])));
    }
    psk.truncate(PSK_LEN);
    Ok(psk)
}

pub struct Files {
    pub settings: PathBuf,
    pub run_dir: PathBuf,
    /// `/etc/tmpfiles.d/cz-tunnel.conf` copies it to `/run` at boot.
    pub kept_uplink: PathBuf,
}

impl Files {
    pub fn setting(&self, key: &str, default: &str) -> String {
        let text = files::text(&self.settings);
        let value = conf::get(&text, key).filter(|value| !value.is_empty());
        value.unwrap_or(default).into()
    }

    pub fn save_setting(&self, key: &str, value: &str) -> Result<()> {
        let value = format!("\"{value}\"");
        conf::save(&self.settings, HEADER, &[(key, &value)], Some(0o600))
    }

    /// The hotspot gets its name and its password when they are needed for the first time.
    pub fn fill_settings(&self) -> Result<()> {
        if self.setting("SHARE_SSID", "").is_empty() {
            let [a, b] = random()?;
            self.save_setting("SHARE_SSID", &format!("CZ-{a:02x}{b:02x}"))?;
        }
        if self.setting("SHARE_PSK", "").is_empty() {
            self.save_setting("SHARE_PSK", &new_psk()?)?;
        }
        Ok(())
    }

    pub fn address(&self) -> String {
        self.setting("SHARE_ADDR", "10.42.0.1/24")
    }

    /// Everybody can read these files, so they have no secrets.
    pub fn publish(&self, name: &str, text: &str) -> Result<()> {
        files::make_dir(&self.run_dir, 0o755)?;
        files::replace(&self.run_dir.join(name), text.as_bytes(), |file| {
            file.set_permissions(Permissions::from_mode(0o644))
        })
    }

    pub fn state(&self) -> State {
        State(files::text(self.run_dir.join("state")))
    }

    /// `mode` is `off`, `hotspot`, `lan`, or `starting-` and a mode.
    pub fn write_state(&self, mode: &str, port: &str, reason: &str, ssid: &str) -> Result<()> {
        let address = if mode == "off" {
            String::new()
        } else {
            self.address()
        };
        let uplink = self.uplink();
        let since = SystemTime::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs();
        let text = format!(
            "MODE={mode}\nIFACE={port}\nREASON={reason}\nSSID={ssid}\nADDR={address}\n\
             UPLINK={uplink}\nSINCE={since}\n"
        );
        self.publish("state", &text)
    }

    pub fn uplink(&self) -> String {
        let name = files::text(self.run_dir.join("uplink"));
        let name: String = name
            .lines()
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        if name.is_empty() {
            DIRECT.into()
        } else {
            name
        }
    }

    pub fn save_uplink(&self, name: &str) -> Result<()> {
        self.publish("uplink", &format!("{name}\n"))
    }

    /// For the next start. A profile in RAM is gone then, so its name does not go to the card.
    pub fn keep_uplink(&self, name: &str) -> Result<()> {
        let profiles = self.kept_uplink.with_file_name("profiles");
        let is_profile = |kind| profiles.join(format!("{name}.{kind}")).is_file();
        if name == DIRECT || !["json", "conf", "yaml", "yml"].into_iter().any(is_profile) {
            return files::remove(&self.kept_uplink);
        }
        files::replace(&self.kept_uplink, format!("{name}\n").as_bytes(), |file| {
            file.set_permissions(Permissions::from_mode(0o644))
        })
    }
}

pub struct State(String);

impl State {
    pub fn get(&self, key: &str) -> &str {
        let value = |line: &'_ str| line.strip_prefix(key)?.strip_prefix('=').map(str::len);
        let last = self
            .0
            .lines()
            .rev()
            .find_map(|line| Some((line, value(line)?)));
        last.map_or("", |(line, len)| &line[line.len() - len..])
    }

    pub fn is_on(&self) -> bool {
        matches!(self.get("MODE"), "hotspot" | "lan")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_passwords() {
        let long = "x".repeat(65);
        for (name, ssid, psk, uplink) in [
            ("", false, false, false),
            ("My CZ", true, false, false),
            ("12345678", true, true, true),
            (&long[..32], true, true, true),
            (&long[..33], false, true, true),
            (&long[..63], false, true, true),
            (&long[..64], false, false, true),
            (&long, false, false, false),
            ("a\"b45678", false, false, false),
            ("a'b45678", false, false, false),
            ("a\nb45678", false, false, false),
            ("hotel-wg.2", true, true, true),
            ("-wg", true, false, false),
            (".wg", true, false, false),
            ("a/b", true, false, false),
        ] {
            let got = (is_ssid(name), is_psk(name), is_uplink(name));
            assert_eq!(got, (ssid, psk, uplink), "{name:?}");
        }
    }

    #[test]
    fn a_new_password_uses_every_letter() {
        let all: String = (0..200).map(|_| new_psk().unwrap()).collect();
        assert_eq!(all.len(), 200 * PSK_LEN);
        assert!(LETTERS
            .iter()
            .all(|letter| all.contains(char::from(*letter))));
        assert!(all.bytes().all(|letter| LETTERS.contains(&letter)));
        assert!(is_psk(&new_psk().unwrap()));
    }

    #[test]
    fn a_state_keeps_every_character_of_a_name() {
        let state = State("MODE=hotspot\nSSID=a = \"b\" # c\nMODE=lan\nXSSID=no\n".into());
        assert_eq!(
            (state.get("SSID"), state.get("MODE")),
            ("a = \"b\" # c", "lan")
        );
        assert_eq!((state.get("IFACE"), state.get("M")), ("", ""));
        assert!(state.is_on() && !State("MODE=starting-lan\n".into()).is_on());
    }
}
