//! Native WayVNC credentials for the password panel, security presets and
//! server startup. Web KVM uses its own private socket.
use super::security::{random_password, Job, Refused};
use flipper_ui::admin::Zeroizing;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

fn directory() -> PathBuf {
    flipper_ui::xdg::config_dir().join("czctl/wayvnc")
}

pub fn warning(value: &str) -> &'static str {
    if !(12..=32).contains(&value.len()) {
        "Use 12 to 32 characters."
    } else if !value.bytes().all(|b| b.is_ascii_graphic()) {
        "Use ASCII without spaces."
    } else {
        ""
    }
}

type Secret = Zeroizing<String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Harden,
    Undo,
}

#[derive(Clone, Copy)]
enum Edit<'a> {
    Prepare,
    Set(&'a str),
    Encryption { required: bool },
    Preset(Preset),
}

const DEFAULT_PASSWORD: &str = "kali";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encryption {
    /// Every viewer can connect, also one without encryption.
    Default,
    Required,
    /// Set by hand to something between the two.
    Custom,
}

struct Login<'a> {
    username: &'a str,
    password: &'a str,
    pam: bool,
    relaxed: bool,
    broken: bool,
}

impl Login<'_> {
    fn default_password(&self) -> bool {
        !self.pam && matches!(self.password, "" | DEFAULT_PASSWORD)
    }

    fn encryption(&self, broken_crypto: bool) -> Encryption {
        match (self.relaxed, self.broken) {
            (false, false) => Encryption::Required,
            (true, broken) if broken || !broken_crypto => Encryption::Default,
            _ => Encryption::Custom,
        }
    }

    fn preset(&self, broken_crypto: bool) -> Option<Preset> {
        match (self.default_password(), self.encryption(broken_crypto)) {
            (false, Encryption::Required) => Some(Preset::Harden),
            (true, Encryption::Default) if matches!(self.username, "" | "kali") => {
                Some(Preset::Undo)
            }
            _ => None,
        }
    }
}

/// Whether the installed WayVNC knows `allow_broken_crypto`. One that does not, such as
/// 0.9.1, refuses to start with it in the config.
fn knows_broken_crypto() -> bool {
    const KEY: &[u8] = b"allow_broken_crypto";
    fs::read("/usr/bin/wayvnc").map_or(true, |bin| bin.windows(KEY.len()).any(|w| w == KEY))
}

fn login(config: &str) -> Login<'_> {
    let (mut username, mut password, mut pam) = ("", "", false);
    // An empty config gets the image defaults on first use.
    let mut relaxed = config.trim().is_empty();
    let mut broken = relaxed;
    for (key, value) in config.lines().filter_map(|line| line.split_once('=')) {
        let value = value.trim();
        match key.trim() {
            "username" => username = value,
            "password" => password = value,
            "enable_pam" => pam = value != "false",
            "relax_encryption" => relaxed = value != "false",
            "allow_broken_crypto" => broken = value != "false",
            _ => {}
        }
    }
    Login { username, password, pam, relaxed, broken }
}

/// The preset that the saved login matches. Neither has Remote VNC on.
pub fn preset() -> Option<Preset> {
    if flipper_ui::desktop::vnc_mode() != "off" || flipper_ui::desktop::vnc_stuck() {
        return None;
    }
    login(&saved().ok()?).preset(knows_broken_crypto())
}

/// Empty before the first use.
fn saved() -> io::Result<Secret> {
    match read_config(&directory().join("config")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Secret::default()),
        other => other,
    }
}

/// `None` if the config cannot be read.
pub fn encryption() -> Option<Encryption> {
    saved().ok().map(|config| login(&config).encryption(knows_broken_crypto()))
}

pub fn has_default_password() -> bool {
    saved().is_ok_and(|config| login(&config).default_password())
}

fn read_config(path: &Path) -> io::Result<Secret> {
    let mut text = Zeroizing::new(String::new());
    open_config(path)?.read_to_string(&mut text)?;
    Ok(text)
}

pub fn status() -> &'static str {
    saved().map_or("Unknown", |config| status_of(&config))
}

fn status_of(config: &str) -> &'static str {
    let saved = login(config);
    if saved.pam {
        "PAM"
    } else if saved.default_password() {
        "Default"
    } else {
        "Changed"
    }
}

fn open_config(path: &Path) -> io::Result<File> {
    let file =
        File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

/// Keep custom usernames, key paths and other viewer settings. Remove all
/// instances of managed keys so duplicate lines cannot override the policy.
fn configure(
    old: &str,
    edit: Edit<'_>,
    broken_crypto: bool,
) -> io::Result<(Secret, Option<Secret>)> {
    let saved = login(old);
    // PAM overrides password= in WayVNC: never claim to have changed the system login.
    if saved.pam && matches!(edit, Edit::Set(_) | Edit::Preset(Preset::Undo)) {
        return Err(io::Error::other("WayVNC uses PAM"));
    }
    let fresh = old.trim().is_empty();
    let encryption = match edit {
        Edit::Encryption { required } => Some(required),
        Edit::Preset(preset) => Some(preset == Preset::Harden),
        _ if fresh => Some(false),
        _ => None,
    };
    let password = match edit {
        Edit::Set(s) if !warning(s).is_empty() => return Err(io::ErrorKind::InvalidInput.into()),
        Edit::Set(s) => Zeroizing::new(s.to_owned()),
        Edit::Preset(Preset::Harden) if saved.default_password() => random_password()?,
        Edit::Preset(Preset::Undo) => Zeroizing::new(DEFAULT_PASSWORD.to_owned()),
        _ if saved.password.is_empty() => Zeroizing::new(DEFAULT_PASSWORD.to_owned()),
        _ => Zeroizing::new(saved.password.to_owned()),
    };
    let mut config = Zeroizing::new(String::with_capacity(old.len() + 256)); // not-a-panel-dimension
    if fresh {
        config.push_str("use_relative_paths=true\nprivate_key_file=tls_key.pem\ncertificate_file=tls_cert.pem\nrsa_private_key_file=rsa_key.pem\n");
    }
    let mut username = false;
    for line in old.lines() {
        if let Some((key, _)) = line.split_once('=') {
            match key.trim() {
                "enable_auth" => continue,
                "relax_encryption" if encryption.is_some() => continue,
                "allow_broken_crypto" if encryption.is_some() || !broken_crypto => continue,
                "username" if matches!(edit, Edit::Preset(Preset::Undo)) => continue,
                "username" => username = true,
                "password" if !saved.pam => continue,
                _ => {}
            }
        }
        config.push_str(line);
        config.push('\n');
    }
    if !username && !saved.pam {
        config.push_str("username=kali\n");
    }
    config.push_str(match encryption {
        Some(true) => "relax_encryption=false\n",
        // Also the older login types, for viewers that have no others.
        Some(false) if broken_crypto => "relax_encryption=true\nallow_broken_crypto=true\n",
        Some(false) => "relax_encryption=true\n",
        None => "",
    });
    config.push_str("enable_auth=true\n");
    if saved.pam {
        return Ok((config, None));
    }
    config.push_str("password=");
    config.push_str(&password);
    config.push('\n');
    Ok((config, Some(password)))
}

fn update(dir: &Path, edit: Edit<'_>) -> io::Result<Option<Secret>> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let lock =
        File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)?;
    lock.lock()?;
    lock.set_permissions(fs::Permissions::from_mode(0o700))?;
    let path = dir.join("config");
    let mut old = Zeroizing::new(String::new());
    match open_config(&path) {
        Ok(mut file) => {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.read_to_string(&mut old)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let (config, password) = configure(&old, edit, knows_broken_crypto())?;
    if *old != *config {
        let tmp = dir.join(".config.new");
        // A power loss can leave a partial copy. The directory lock excludes
        // both another panel edit and first-run provisioning.
        if let Err(e) = fs::remove_file(&tmp) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
        }
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let result = (|| {
            file.write_all(config.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
    }
    Ok(password)
}

pub fn prepare(preset: Option<Preset>) -> io::Result<()> {
    if preset.is_some() && flipper_ui::desktop::vnc_mode() != "off" {
        return Err(io::Error::other("turn Remote VNC off first"));
    }
    update(&directory(), preset.map_or(Edit::Prepare, Edit::Preset)).map(drop)
}

pub fn current() -> io::Result<Secret> {
    update(&directory(), Edit::Prepare)?.ok_or_else(|| io::Error::other("WayVNC uses PAM"))
}

pub fn change(password: Secret) -> Job {
    spawn(move || {
        save(Edit::Set(&password), "VNC password unchanged.")?;
        Ok(vec!["VNC password saved.".into()])
    })
}

pub fn require_encryption(required: bool) -> Job {
    spawn(move || {
        save(Edit::Encryption { required }, "VNC encryption unchanged.")?;
        let now = if required { "required" } else { "default" };
        Ok(vec![format!("VNC encryption: {now}.")])
    })
}

fn spawn(work: impl FnOnce() -> Result<Vec<String>, Refused> + Send + 'static) -> Job {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = work();
        super::security::audit_again();
        let _ = tx.send(result);
    });
    rx
}

fn save(edit: Edit<'_>, unchanged: &'static str) -> Result<(), Refused> {
    update(&directory(), edit)
        .map_err(|_| Refused { heading: unchanged, why: "Check the WayVNC config.".into() })?;
    // A running server holds the old login in memory.
    let unit = "cz-desktop-vnc.service";
    let active = Command::new("systemctl").args(["is-active", "--quiet", unit]).status();
    // Exit 3 means inactive. On a query error, fail closed by stopping VNC.
    if !matches!(active, Ok(s) if s.code() == Some(3)) {
        let control = |action| {
            Command::new("sudo")
                .args(["-n", "/usr/bin/systemctl", action, unit])
                .status()
                .is_ok_and(|s| s.success())
        };
        let enabled = flipper_ui::desktop::vnc_mode() != "off";
        if !active.is_ok_and(|s| s.success()) || !control(if enabled { "restart" } else { "stop" })
        {
            let stopped = control("stop");
            return Err(Refused {
                heading: "VNC login saved.",
                why: if stopped { "VNC stopped. Try again." } else { "Reboot to drop old login." }
                    .into(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configure(old: &str, edit: Edit<'_>) -> io::Result<(Secret, Option<Secret>)> {
        super::configure(old, edit, true)
    }
    use std::os::unix::fs::{symlink, MetadataExt};

    const IMAGE: &str = "username=kali\npassword=kali\nenable_auth=true\nrelax_encryption=true\nallow_broken_crypto=true\n";

    #[test]
    fn the_default_login_stays_until_it_is_changed() {
        for old in ["", IMAGE] {
            let (config, password) = configure(old, Edit::Prepare).unwrap();
            assert!(password.unwrap().as_str() == "kali");
            assert_eq!(status_of(&config), "Default");
            assert_eq!(login(&config).preset(true), Some(Preset::Undo));
            assert_eq!(login(old).preset(true), Some(Preset::Undo), "also before the first use");
            let (again, _) = configure(&config, Edit::Prepare).unwrap();
            assert!(*again == *config);
        }
        let (config, _) = configure("password=kali\nenable_auth=false\n", Edit::Prepare).unwrap();
        assert!(config.contains("enable_auth=true") && !config.contains("enable_auth=false"));
    }

    #[test]
    fn encryption_and_password_change_apart_from_each_other() {
        let (strict, password) = configure(IMAGE, Edit::Encryption { required: true }).unwrap();
        assert!(password.unwrap().as_str() == "kali");
        assert!(strict.contains("relax_encryption=false") && !strict.contains("broken"));
        assert_eq!(login(&strict).preset(true), None, "the password is still the default");
        let (changed, _) = configure(&strict, Edit::Set("manual-secret")).unwrap();
        assert_eq!(login(&changed).preset(true), Some(Preset::Harden));
        let (relaxed, _) = configure(&changed, Edit::Encryption { required: false }).unwrap();
        assert!(
            login(&relaxed).encryption(true) == Encryption::Default
                && login(&relaxed).password == "manual-secret"
        );
        let (kept, _) = configure("relax_encryption=true\n", Edit::Prepare).unwrap();
        assert!(!kept.contains("allow_broken_crypto"), "no looser than it was");
        let (pam, _) = configure("enable_pam=true\n", Edit::Encryption { required: true }).unwrap();
        assert!(!pam.contains("password="));
    }

    #[test]
    fn custom_credentials_and_unrelated_settings_survive() {
        let old =
            "# local settings\nusername=other\nprivate_key_file=/my/key\npassword=old=secret\n";
        let (config, secret) = configure(old, Edit::Prepare).unwrap();
        assert!(secret.unwrap().as_str() == "old=secret");
        let (new, _) = configure(&config, Edit::Set("new=secret!123")).unwrap();
        assert!(new.starts_with("# local settings\nusername=other\nprivate_key_file=/my/key\n"));
        assert!(!new.contains("old=secret"));
        assert!(new.ends_with("password=new=secret!123\n"));
        let (pam, secret) =
            configure("enable_pam=true\nenable_auth=false\n", Edit::Prepare).unwrap();
        assert!(secret.is_none());
        assert!(pam.contains("enable_pam=true\nenable_auth=true"));
        assert!(configure("enable_pam=true\n", Edit::Set("new=secret!123")).is_err());
    }

    #[test]
    fn panel_and_writer_reject_short_or_ambiguous_values() {
        for value in [
            "kali",
            "abc",
            "with spaces here",
            "新password12345",
            "password\nenable_auth=false",
            &"a".repeat(33),
        ] {
            assert!(!warning(value).is_empty());
            assert!(configure("", Edit::Set(value)).is_err());
        }
        assert!(warning(&"X".repeat(32)).is_empty());
    }

    #[test]
    fn an_older_wayvnc_never_sees_the_setting_it_rejects() {
        let presets = [Edit::Prepare, Edit::Preset(Preset::Undo)];
        for (old, edit) in ["", IMAGE].into_iter().flat_map(|old| presets.map(|e| (old, e))) {
            let (config, _) = super::configure(old, edit, false).unwrap();
            assert!(config.contains("relax_encryption=true") && !config.contains("broken"));
            assert_eq!(login(&config).preset(false), Some(Preset::Undo));
        }
    }

    #[test]
    fn half_relaxed_encryption_is_neither_option() {
        for config in ["relax_encryption=true\n", "allow_broken_crypto=true\n"] {
            assert_eq!(login(config).encryption(true), Encryption::Custom);
            let (kept, _) = configure(config, Edit::Prepare).unwrap();
            assert_eq!(login(&kept).encryption(true), Encryption::Custom);
            let (all, _) = configure(config, Edit::Encryption { required: false }).unwrap();
            assert_eq!(login(&all).encryption(true), Encryption::Default);
        }
    }

    #[test]
    fn harden_replaces_only_the_default_password_and_undo_restores_it() {
        let (hardened, password) = configure(IMAGE, Edit::Preset(Preset::Harden)).unwrap();
        assert!(warning(&password.unwrap()).is_empty());
        assert_eq!(login(&hardened).preset(true), Some(Preset::Harden));
        let (again, _) = configure(&hardened, Edit::Preset(Preset::Harden)).unwrap();
        assert!(*again == *hardened);
        let own = "username=other\npassword=my-own-secret\nrelax_encryption=true\n";
        let (hardened, password) = configure(own, Edit::Preset(Preset::Harden)).unwrap();
        assert!(password.unwrap().as_str() == "my-own-secret");
        assert_eq!(login(&hardened).encryption(true), Encryption::Required);
        let (undone, password) = configure(&hardened, Edit::Preset(Preset::Undo)).unwrap();
        assert!(password.unwrap().as_str() == "kali" && !undone.contains("other"));
        assert_eq!(login(&undone).preset(true), Some(Preset::Undo));
        let (pam, _) = configure("enable_pam=true\n", Edit::Preset(Preset::Harden)).unwrap();
        assert_eq!(login(&pam).preset(true), Some(Preset::Harden));
        assert!(configure("enable_pam=true\n", Edit::Preset(Preset::Undo)).is_err());
    }

    #[test]
    fn status_reads_the_login_wayvnc_would_use() {
        for (config, label) in [
            ("", "Default"),
            ("username=other\npassword = kali  \n", "Default"),
            ("password=kali\npassword=user-set\n", "Changed"),
            ("password=kali\nenable_pam=true\n", "PAM"),
        ] {
            assert_eq!(status_of(config), label);
        }
    }

    #[test]
    fn first_use_is_private_concurrent_and_atomic() {
        let dir =
            std::env::temp_dir().join(format!("cz-wayvnc-{}", random_password().unwrap().as_str()));
        let path = dir.join("config");
        let secret = std::thread::scope(|scope| {
            let first = scope.spawn(|| update(&dir, Edit::Prepare).unwrap());
            let second = update(&dir, Edit::Prepare).unwrap();
            assert!(first.join().unwrap().as_deref() == second.as_deref());
            second
        });
        assert!(secret.unwrap().as_str() == "kali");
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let inode = path.metadata().unwrap().ino();
        update(&dir, Edit::Set("fresh-password")).unwrap();
        assert_ne!(inode, path.metadata().unwrap().ino());
        assert!(update(&dir, Edit::Prepare).unwrap().unwrap().as_str() == "fresh-password");
        fs::rename(&path, dir.join("original")).unwrap();
        symlink("original", &path).unwrap();
        assert!(update(&dir, Edit::Prepare).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
