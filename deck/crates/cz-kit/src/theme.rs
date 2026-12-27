//! The palette and the status bar, the way the shell's own hosted apps get them.
//!
//! The colours are the shell's tokens (`crates/flipper-ui/tokens.toml`) in the
//! `FlipperTheme` global, and which palette is live (Kali Dark, OG Flipper,
//! Flipper Mono, Catppuccin Mocha) is the user's choice in czctl's settings,
//! read with the shell's own `theme_choice`.
//!
//! Lookup order: `CZ_THEME` env (tests, screenshots), then czctl's choice.

pub use flipctl_app::theme_choice::ThemeChoice;

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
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
}
