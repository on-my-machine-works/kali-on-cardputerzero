//! Route camera imports without putting network credentials in recent values.
use super::qr_scanner::{Import, QrFilter, QrModalCopy, QrScanSession};
use cz_hub::{Hub, Kind, Target};
use flipper_ui::{desktop, wifi, xdg};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

pub fn open() -> QrScanSession {
    let copy = QrModalCopy {
        tab: "QR Scanner",
        prompt_title: "Scan a QR code",
        prompt_lines: ["Text or URL".into(), "Wi-Fi or WireGuard".into(), "SSH public key".into()],
        busy_title: "Reading QR",
        busy_lines: ["Checking format".into(), "Please wait".into()],
        timeout_hint: "Keep the code in view",
    };
    QrScanSession::open(QrFilter::Any, 25.0, copy, route)
}

fn route(payload: String) -> Result<Import, String> {
    // Ignore a BOM or whitespace for classification only. Preserve copied text.
    let candidate = payload.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if candidate.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("WIFI:")) {
        let qr = wifi::parse_wifi_qr(candidate).ok_or("Invalid Wi-Fi QR")?;
        wifi::connect_qr(&qr).map_err(|_| "Wi-Fi connection failed")?;
        return Ok(Import::Message(vec!["Wi-Fi connected.".into()]));
    }
    if candidate.lines().any(|s| s.trim().eq_ignore_ascii_case("[Interface]")) {
        let ram = super::tunnel::qr_scan_ram_only(super::tunnel::TunnelRow::ScanQr).unwrap_or(true);
        return super::tunnel::import_qr_payload(candidate, ram).map(Import::Message);
    }
    if candidate.starts_with("ssh-ed25519") || candidate.starts_with("ssh-rsa") {
        return public_key(candidate).map_err(|_| "Invalid SSH public key".into());
    }
    if payload.contains("PRIVATE KEY-----")
        || candidate.lines().any(|s| s.trim_start().starts_with("PrivateKey"))
    {
        return Err("Private key skipped".into());
    }
    if let Some((scheme, rest)) = candidate.split_once("://") {
        if matches!(
            scheme.to_ascii_lowercase().as_str(),
            "otpauth"
                | "vmess"
                | "vless"
                | "ss"
                | "tuic"
                | "wg"
                | "wireguard"
                | "hy2"
                | "hysteria2"
                | "trojan"
        ) || rest.split(['/', '?', '#']).next().is_some_and(|s| s.contains('@'))
        {
            return Err("Credential URL skipped".into());
        }
    }
    let kind = if payload.starts_with("https://") || payload.starts_with("http://") {
        Kind::Uri
    } else {
        Kind::Text
    };
    let mut lines = Vec::new();
    if !payload.chars().any(char::is_control) {
        Hub::open()
            .push(Target::new(kind, &payload, "cz-qr", "QR Scanner"))
            .map_err(|_| "Could not save recent value")?;
        lines.push("Saved to recent values.".into());
    }
    if desktop::socket_live() {
        if copy_to_sway(&payload).is_ok() {
            lines.push("Copied to desktop.".into());
        } else if !lines.is_empty() {
            lines.push("Desktop copy failed.".into());
        }
    }
    if lines.is_empty() {
        return Err("Multiline needs desktop".into());
    }
    Ok(Import::Message(lines))
}

fn copy_to_sway(payload: &str) -> io::Result<()> {
    let env = fs::read_to_string(xdg::runtime_dir().join("cz-desktop-env"))?;
    let display = env
        .lines()
        .find_map(|l| l.strip_prefix("export WAYLAND_DISPLAY="))
        .ok_or_else(|| io::Error::other("missing Wayland display"))?;
    let mut child =
        Command::new("wl-copy").env("WAYLAND_DISPLAY", display).stdin(Stdio::piped()).spawn()?;
    let sent = child.stdin.take().unwrap().write_all(payload.as_bytes());
    if !child.wait()?.success() {
        return Err(io::Error::other("clipboard unavailable"));
    }
    sent
}

fn public_key(payload: &str) -> io::Result<Import> {
    let invalid = || io::Error::other("invalid key");
    let mut fields = payload.split_ascii_whitespace();
    let algorithm = fields.next().ok_or_else(invalid)?;
    let data = fields.next().ok_or_else(invalid)?;
    if !matches!(algorithm, "ssh-ed25519" | "ssh-rsa") || payload.chars().any(char::is_control) {
        return Err(invalid());
    }
    let key = format!("{algorithm} {data}");
    let fingerprint = fingerprint(&key)?;
    Ok(Import::PublicKey { key, fingerprint })
}

/// The 43 characters after `SHA256:` that name a public key.
pub fn fingerprint(key: &str) -> io::Result<String> {
    let invalid = || io::Error::other("invalid key");
    let mut child = Command::new("ssh-keygen")
        .args(["-l", "-E", "sha256", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = writeln!(child.stdin.take().unwrap(), "{key}");
    let output = child.wait_with_output()?;
    sent?;
    if !output.status.success() {
        return Err(invalid());
    }
    let line = String::from_utf8_lossy(&output.stdout);
    line.split_whitespace()
        .nth(1)
        .and_then(|s| s.strip_prefix("SHA256:"))
        .filter(|s| s.is_ascii() && s.len() == 43)
        .map(str::to_string)
        .ok_or_else(invalid)
}

/// Only called after the user confirms the fingerprint and login password.
pub fn authorize(home: &Path, key: &str) -> io::Result<&'static str> {
    let dir = home.join(".ssh");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid .ssh directory"));
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(dir.join("authorized_keys"))?;
    file.try_lock()?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("invalid authorized_keys"));
    }
    let mut keys = String::new();
    file.read_to_string(&mut keys)?;
    let data =
        key.split_ascii_whitespace().nth(1).ok_or_else(|| io::Error::other("missing key"))?;
    if keys.lines().any(|l| l.split_ascii_whitespace().any(|word| word == data)) {
        return Ok("SSH key already present.");
    }
    let separator = if keys.is_empty() || keys.ends_with('\n') { "" } else { "\n" };
    file.write_all(format!("{separator}{key}\n").as_bytes())?;
    file.sync_all()?;
    Ok("SSH public key added.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_key_requires_confirmation_and_is_added_once() {
        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f";
        let Ok(Import::PublicKey { key, fingerprint }) = route(format!("{key} laptop")) else {
            panic!("expected fingerprint review");
        };
        assert_eq!(fingerprint.len(), 43);
        let home = std::env::temp_dir().join(format!("cz-qr-key-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        let file = home.join(".ssh/authorized_keys");
        authorize(&home, &key).unwrap();
        authorize(&home, &key).unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), format!("{key}\n"));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn malformed_credentials_never_fall_back_to_text() {
        for value in [
            "WIFI:",
            "wifi:",
            "  \u{feff}WIFI:",
            "  VMESS://opaque",
            "\u{feff}wg://opaque",
            "ssh-rsa bad",
            "ssh-ed25519 foo\nssh-rsa bar",
            "-----BEGIN PRIVATE KEY-----",
            "  PrivateKey = abc",
            "https://user:pw@example.org",
            "otpauth://totp/test",
        ] {
            assert!(route(value.into()).is_err());
        }
    }
}
