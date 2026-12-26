//! The palette and the status bar, the way the shell's own hosted apps get them.
//!
//! The colours are the shell's tokens (`crates/flipper-ui/tokens.toml`) in the
//! `FlipperTheme` global, and which palette is live (Kali Dark, OG Flipper,
//! Flipper Mono, Catppuccin Mocha) is the user's choice in czctl's settings,
//! read with the shell's own `theme_choice`.
//!
//! Lookup order: `CZ_THEME` env (tests, screenshots), then czctl's choice.

use std::path::{Path, PathBuf};

pub use flipctl_app::theme_choice::ThemeChoice;

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn home() -> PathBuf {
    non_empty_env("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/home/kali"))
}

fn config_dir() -> PathBuf {
    non_empty_env("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
}

fn newest_pref(base: &Path, name: &str) -> Option<String> {
    let mut found: Vec<(std::time::SystemTime, String)> = ["czctl", "flipctl"]
        .iter()
        .filter_map(|d| {
            let p = base.join(d).join(name);
            let m = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
            Some((m, std::fs::read_to_string(&p).ok()?))
        })
        .collect();
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().next().map(|(_, s)| s)
}

/// A czctl/flipctl user preference (`$XDG_CONFIG_HOME/{czctl,flipctl}/<name>`), newest wins.
pub fn config_pref(name: &str) -> Option<String> {
    newest_pref(&config_dir(), name)
}

/// The palette czctl has active.
pub fn load() -> ThemeChoice {
    if let Some(c) = non_empty_env("CZ_THEME").and_then(|v| ThemeChoice::parse(&v)) {
        return c;
    }
    flipctl_app::theme_choice::load()
}

/// Normalise a `Status` reading so headless CI / fixture captures without
/// `/sys/class/power_supply` still render a complete Flipper status bar.
pub fn normalize_status(mut s: flipctl_app::Status) -> flipctl_app::Status {
    if std::env::var_os("CZ_FIXTURE_DIR").is_none() {
        return s;
    }
    s.clock = Some(flipctl_app::clock::Time { hour: 13, minute: 37, twelve: false });
    if s.battery < 0 {
        s.battery = 94;
        if matches!(s.ethernet, flipctl_app::Ethernet::Down) && !s.wifi_connected {
            s.ethernet = flipctl_app::Ethernet::Real;
        }
    }
    s
}

/// Push a palette into the app's `FlipperTheme` global.
#[macro_export]
macro_rules! apply_theme {
    ($ui:expr, $Global:ident) => {
        $crate::apply_theme!($ui, $Global, $crate::theme::load())
    };
    ($ui:expr, $Global:ident, $choice:expr) => {{
        use $crate::slint::ComponentHandle as _;
        let choice: $crate::theme::ThemeChoice = $choice;
        $crate::flipctl_app::apply_slint_palette!($ui.global::<$Global>(), choice.palette());
    }};
}

/// Keep the shell's status bar and palette live in an app window: the bar's
/// reading (battery, Wi-Fi, Ethernet, modem) as czctl's own bar shows it, and
/// the palette the user picks in czctl's settings, both checked every second.
/// Keep the returned timer for as long as the window lives.
#[macro_export]
macro_rules! attach_panel {
    ($ui:expr, $Status:ident, $Theme:ident) => {{
        use $crate::slint::ComponentHandle as _;
        let ui = $ui;
        let mut source = $crate::flipctl_app::StatusSource::new(::std::time::Duration::from_secs(2));
        let mut theme = $crate::theme::load();
        let initial = source.poll().unwrap_or_else(|| source.current());
        $crate::flipctl_app::apply_status!(ui, $Status, $crate::theme::normalize_status(initial));
        $crate::apply_theme!(ui, $Theme, theme);
        let weak = ui.as_weak();
        let timer = $crate::slint::Timer::default();
        timer.start($crate::slint::TimerMode::Repeated, ::std::time::Duration::from_secs(1), move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(now) = source.poll() {
                $crate::flipctl_app::apply_status!(&ui, $Status, $crate::theme::normalize_status(now));
            }
            let next = $crate::theme::load();
            if next != theme {
                theme = next;
                $crate::apply_theme!(ui, $Theme, theme);
            }
        });
        timer
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_override_wins() {
        std::env::set_var("CZ_THEME", "og-flipper");
        assert_eq!(load(), ThemeChoice::OgFlipper);
        std::env::set_var("CZ_THEME", "catppuccin-mocha");
        assert_eq!(load(), ThemeChoice::CatppuccinMocha);
        std::env::remove_var("CZ_THEME");
    }

    #[test]
    fn prefs_pick_the_newest_file() {
        let dir = std::env::temp_dir().join(format!("cz-kit-pref-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("czctl")).unwrap();
        std::fs::create_dir_all(dir.join("flipctl")).unwrap();
        std::fs::write(dir.join("czctl/x"), "old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("flipctl/x"), "new").unwrap();
        assert_eq!(newest_pref(&dir, "x").as_deref(), Some("new"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
